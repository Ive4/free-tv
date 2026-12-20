import { selectCategorySource, playerPanel, chooseEpisode } from "./frontend-navigation.mjs";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { join } from "node:path";

export async function testPluginSourceSwitch({ page, dispatch, root, base, output, report, rail }) {
  const template = await readFile(join(root, "src-tauri/crates/hpp/tests/fixtures/source-switch.js"), "utf8");
  const ids = ["fixture.switch-a", "fixture.switch-b", "fixture.switch-fail"];
  for (const [i, id] of ids.entries()) {
    const code = template.replaceAll("__FIXTURE_BASE__", base).replaceAll("__PLUGIN_ID__", id).replaceAll("__PLUGIN_NAME__", ["原始虚构源", "候选虚构源", "失败虚构源"][i]);
    const installed = await dispatch({ action: "import", params: { code } });
    assert(installed.ok && installed.value.status === "ready", JSON.stringify(installed));
  }
  const operation = async (action, params) => { const r = await dispatch({ action, params }); assert(r.ok, JSON.stringify(r)); return r.value; };
  const inspect = async id => JSON.parse((await operation("call", { id, method: "ui.submit", args: { actionId: "inspect", values: {} }, requestId: crypto.randomUUID() })).message);
  const associations = () => operation("library.sources.get", { pluginId: ids[0], mediaId: "same" });
  const pauseAt = async seconds => {
    const saved = page.waitForResponse(r => {
      if (!r.url().endsWith("/__hpp_test_ipc")) return false;
      const p = r.request().postDataJSON(); return p.action === "library.progress.set" && p.params.positionSec >= seconds;
    });
    await page.waitForFunction(seconds => document.querySelector("video")?.currentTime >= seconds, seconds);
    await page.locator("video").click();
    await saved;
  };
  await page.reload(); await selectCategorySource(page,"原始虚构源");
  await page.locator(".category-listing").getByRole("button", { name: /跨源合成作品/ }).click();
  await chooseEpisode(page, 'a:actual');
  await page.waitForFunction(() => document.querySelector("video")?.currentTime > 0.5);
  await pauseAt(2);
  await playerPanel(page, '详情');
  const details = page.getByRole("dialog", { name: "作品详情", exact: true });
  await details.getByRole("button", { name: "本地收藏", exact: true }).click();
  await details.getByRole("button", { name: "取消本地收藏", exact: true }).waitFor();
  await details.getByRole("button", { name: "追更这部作品", exact: true }).click();
  await playerPanel(page, '播放设置'); await page.getByRole('button', { name: '换源', exact: true }).click();
  let dialog = page.getByRole("dialog", { name: "换源 · 跨源合成作品", exact: true });
  await dialog.getByRole("button", { name: "重试 · 失败虚构源", exact: true }).waitFor();
  assert.equal(await dialog.getByRole("alert").count(), 0);
  await dialog.locator(".hpp-source-candidates button").filter({ hasText: "候选虚构源" }).first().waitFor();
  const ranked = await dialog.locator(".hpp-source-candidates button").allTextContents();
  assert(ranked[0].includes("标题一致"), "Exact compatible titles rank first");
  assert(ranked.at(-1).includes("相似候选"), "Approximate title ranks after exact candidates");
  assert.equal((await inspect(ids[1])).query.query, "跨源合成作品");
  assert.equal((await associations()).length, 0, "Search must not establish associations");
  await dialog.getByRole("button", { name: "取消", exact: true }).click();
  assert.equal((await associations()).length, 0);
  const choose = async id => {
    await playerPanel(page, '播放设置'); await page.getByRole('button', { name: '换源', exact: true }).click();
    dialog = page.getByRole("dialog", { name: "换源 · 跨源合成作品", exact: true });
    // Matching candidate IDs are opaque; use their stable sequence through the fixture's labels.
    const candidate = dialog.locator(".hpp-source-candidates button").filter({ hasText: "候选虚构源" });
    await candidate.first().waitFor();
    const index = { same: 0, ambiguous: 1, paged: 2, "index-only": 3, conflict: 4, similar: 5 }[id];
    await candidate.nth(index).click();
    await dialog.getByLabel("新来源分集", { exact: true }).waitFor();
  };
  await choose("same");
  assert.equal(await dialog.getByLabel("新来源分集", { exact: true }).inputValue(), JSON.stringify(["b:list", "b:actual"]));
  const carry = dialog.getByRole("checkbox", { name: /沿用原来源播放位置/ });
  await carry.waitFor(); assert.equal(await carry.isChecked(), false);
  await dialog.getByRole("button", { name: "换源播放", exact: true }).click();
  await page.waitForFunction(() => document.querySelector("video")?.currentTime > 0 && document.querySelector("video")?.currentTime < 1.5);
  assert.equal((await inspect(ids[1])).playback.episodeId, "b:actual");
  assert.equal((await associations()).length, 1);
  const original = await operation("library.get", { pluginId: ids[0], mediaId: "same" });
  assert(original.favorite && original.tracking && original.lastProgress.positionSec >= 2);
  await pauseAt(1);
  await playerPanel(page, '播放设置'); await page.getByRole('button', { name: '换源', exact: true }).click();
  dialog = page.getByRole("dialog", { name: "换源 · 跨源合成作品", exact: true });
  await dialog.locator(".hpp-source-candidates button").filter({ hasText: "原始虚构源" }).click();
  await dialog.getByRole("status").filter({ hasText: "优先使用新来源进度" }).waitFor();
  assert.equal(await dialog.getByRole("checkbox", { name: /沿用原来源播放位置/ }).count(), 0);
  await dialog.getByRole("button", { name: "换源播放", exact: true }).click();
  await page.waitForFunction(() => document.querySelector("video")?.currentTime >= 2);
  await pauseAt(2.5);
  // No old-position inference from an ambiguous season/episode match.
  await choose("ambiguous");
  assert.equal(await dialog.getByLabel("新来源分集", { exact: true }).inputValue(), "");
  await dialog.getByLabel("新来源分集", { exact: true }).selectOption(JSON.stringify(["b:list", "b:ambiguous:two"]));
  await dialog.getByRole("checkbox", { name: /沿用原来源播放位置/ }).check();
  await page.screenshot({ path: join(output, "source-switch-confirmation.png") });
  const oldSource = await page.locator("video").evaluate(v => v.currentSrc);
  await dialog.getByRole("button", { name: "换源播放", exact: true }).click();
  await dialog.waitFor({ state: "hidden" });
  await page.waitForFunction(old => { const v = document.querySelector("video"); return v?.currentSrc && v.currentSrc !== old && v.currentTime >= 2.5; }, oldSource);
  assert.equal((await inspect(ids[1])).playback.episodeId, "b:ambiguous:two");
  // Return to original via the local library and select a paged candidate.
  await page.getByRole("button", {name:"返回",exact:true}).click();
  await rail.getByRole("button", { name: "我的", exact: true }).click();
  await page.getByRole("navigation",{name:"片库分栏"}).getByRole("button",{name:/^收藏/}).click();
  const originalCard = page.locator(".hpp-local-library .hpp-local-entry").filter({ hasText: "原始虚构源" });
  await originalCard.locator("summary").click();
  await originalCard.getByRole("button", { name: "关联来源", exact: true }).click();
  await originalCard.getByRole("button", { name: /候选虚构源/ }).first().waitFor();
  await originalCard.getByRole("button", { name: "查看作品", exact: true }).click();
  await chooseEpisode(page, 'a:actual');
  await page.waitForFunction(() => document.querySelector("video")?.currentTime >= 2.5);
  await page.evaluate(() => document.querySelector("video").pause());
  await choose("paged");
  assert.equal(await dialog.getByLabel("新来源分集", { exact: true }).inputValue(), "");
  await dialog.getByRole("button", { name: "加载分集 · 候选正片", exact: true }).click();
  await dialog.getByRole("option", { name: /b:paged:actual/ }).waitFor({ state: "attached" });
  await dialog.getByLabel("新来源分集", { exact: true }).selectOption(JSON.stringify(["b:list", "b:paged:actual"]));
  await dialog.getByRole("checkbox", { name: /沿用原来源播放位置/ }).waitFor();
  const oldPagedSource = await page.locator("video").evaluate(v => v.currentSrc);
  await dialog.getByRole("button", { name: "换源播放", exact: true }).click();
  await dialog.waitFor({ state: "hidden" });
  await page.waitForFunction(old => { const v = document.querySelector("video"); return v?.currentSrc && v.currentSrc !== old && v.currentTime > 0.2; }, oldPagedSource);
  assert.equal((await inspect(ids[1])).playback.episodeId, "b:paged:actual");
  const rules = await page.evaluate(async () => {
    const { matchedSourceEpisode } = await import("/src/plugins/sourceMatching.ts");
    const previous = { id: "old", index: 1, episodeNumber: 1 };
    const detail = episodes => ({ id: "new", title: "New", playlists: [{ id: "p", episodes }] });
    return {
      noSeason: matchedSourceEpisode(previous, detail([{ id: "new", index: 99, episodeNumber: 1 }]))?.episode.id,
      indexOnly: !matchedSourceEpisode({ id: "old", index: 1 }, detail([{ id: "new", index: 1 }])),
      conflictingSeason: !matchedSourceEpisode(previous, detail([{ id: "new", index: 1, season: 1, episodeNumber: 1 }])),
      incomplete: !matchedSourceEpisode(previous, { id: "new", title: "New", playlists: [{ id: "p", next: "more", episodes: [{ id: "new", index: 1, episodeNumber: 1 }] }] }),
    };
  });
  assert.deepEqual(rules, { noSeason: "new", indexOnly: true, conflictingSeason: true, incomplete: true });
  await page.getByRole("button", {name:"返回",exact:true}).click();
  await rail.getByRole("button", { name: "首页", exact: true }).click();
  for (const id of ids) await operation("remove", { id });
  assert((await associations()).length >= 2, "Uninstall retains local source associations");
  await page.reload();
  report.passed.push("Cross-source search ranks exact compatible titles, isolates failures, requires explicit confirmation, persists associations without moving favorites/tracking/progress, uses target progress first, carries seconds only when checked, prompts for ambiguous/index-only identities and resolves manually selected paged episodes");
  await testLinkedSourceResume({ page, dispatch, base, report });
}

async function testLinkedSourceResume({ page, dispatch, base, report }) {
  const oldId = "fixture.resume-a", newId = "fixture.resume-b";
  const title = "关联片源续播夹具";
  const cases = ["paged", "ambiguous", "zero", "cancel"];
  const operation = async (action, params) => {
    const result = await dispatch({ action, params });
    assert(result.ok, JSON.stringify(result));
    return result.value;
  };
  for (const id of [oldId, newId]) {
    const fromOld = id === oldId;
    const code = `
      export const meta={id:${JSON.stringify(id)},name:${JSON.stringify(fromOld ? title : "关联候选源")},version:"1.0.0",protocol:1,allowInsecureHttp:true,defaultHeaders:{"X-Fixture-Token":"local-fixture"}};
      const item=id=>({id,title:${JSON.stringify(title)}+id});
      const ep=(id,episodeNumber)=>({id,index:episodeNumber,season:2,episodeNumber,label:id});
      export default hg=>({
        home:{getSections(){return {items:[{id:"resume",layout:"row",items:${JSON.stringify(cases)}.map(item)}]};}},
        catalog:{getCategories(){return [{id:"all",label:"全部"}];},list(){return {items:${JSON.stringify(cases)}.map(item),next:null};}},
        media:{
          getDetail({id}){return {...item(id),playlists:[{id:"main",episodes:${fromOld}
            ? [ep("old:4",4),ep("old:5",5)]
            : id==="ambiguous" ? [ep("new:a",4),ep("new:b",4)] : [],...(!${fromOld} && id!=="ambiguous" ? {next:"opaque"} : {})}]};},
          listEpisodes(){return {items:[ep("new:4",4)],next:null};},
          resolvePlayback(args){
            if(${fromOld} && args.reason==="refresh")throw new hg.PluginError("UPSTREAM_CHANGED","原地址已失效");
            return {streams:[{url:${JSON.stringify(base + "/clip.mp4")},format:"progressive"}]};
          }
        }
      });
    `;
    assert.equal((await operation("import", { code })).status, "ready");
  }
  for (const id of cases) {
    const item = { id, title: title + id };
    await operation("library.sources.link", { from: { pluginId: oldId, item }, to: { pluginId: newId, item } });
  }
  await operation("library.progress.set", {
    pluginId: newId, mediaId:"zero", playlistId:"main", episodeId:"new:4", positionSec:4,
  });

  const requests = [];
  page.on("request", request => {
    if (!request.url().endsWith("/__hpp_test_ipc")) return;
    requests.push(request.postDataJSON());
  });
  const start = async id => {
    await page.reload();
    await selectCategorySource(page, title);
    await page.getByRole("button", { name:title + id, exact:false }).first().click();
    await chooseEpisode(page, "old:4");
    await page.waitForFunction(() => document.querySelector("video")?.currentTime > 0);
    await page.locator("video").evaluate(video => video.pause());
  };
  const fail = async time => {
    await page.locator("video").evaluate((video, time) => {
      video.currentTime = time;
      video.dispatchEvent(new Event("timeupdate"));
    }, time);
    await page.waitForFunction(() => !document.querySelector("video")?.seeking);
    await page.locator("video").evaluate(video => video.dispatchEvent(new Event("error")));
  };
  const targetPrepared = mediaId => requests.some(r => r.action === "media.prepare" && r.params.id === newId &&
    r.params.args.mediaId === mediaId && r.params.args.episodeId === "new:4");

  await start("paged");
  const original = await page.locator("video").evaluate(video => video.currentSrc);
  const resumeAt = 3;
  await fail(resumeAt);
  await page.waitForFunction(({ original, resumeAt }) => {
    const video = document.querySelector("video");
    return video?.currentSrc !== original && video?.currentTime >= resumeAt && !video.paused;
  }, { original, resumeAt }, { timeout: 5000 });
  assert(targetPrepared("paged"), "linked_source_resumes_paginated_episode");
  assert(requests.some(req => req.action === "call" && req.params.method === "media.listEpisodes" &&
    req.params.id === newId && req.params.args.cursor === "opaque"));
  await page.getByRole("button", { name:"返回", exact:true }).click();

  await start("ambiguous");
  await fail(5);
  const choice = page.getByRole("dialog", { name:/换源/ });
  await choice.getByLabel("新来源分集", { exact:true }).waitFor({ timeout:5000 });
  assert.equal(await choice.getByLabel("新来源分集", { exact:true }).inputValue(), "");
  assert(!requests.some(r => r.action === "media.prepare" && r.params.id === newId && r.params.args.mediaId === "ambiguous"),
    "ambiguous_linked_source_asks_for_episode");
  await choice.getByRole("button", { name:"取消", exact:true }).click();
  await page.getByRole("button", { name:"返回", exact:true }).click();

  await start("zero");
  const oldZero = await page.locator("video").evaluate(video => video.currentSrc);
  await fail(0);
  await page.waitForFunction(old => {
    const video = document.querySelector("video");
    return video?.currentSrc && video.currentSrc !== old && video.currentTime > 0 && video.currentTime < 2;
  }, oldZero, { timeout:5000 });
  assert(targetPrepared("zero"), "a current zero position takes precedence over an old destination position");
  await page.getByRole("button", { name:"返回", exact:true }).click();

  await start("cancel");
  let finishDetail, intercepted;
  const blocked = new Promise(resolve => { intercepted = resolve; });
  const release = new Promise(resolve => { finishDetail = resolve; });
  const delay = async route => {
    const request = route.request().postDataJSON();
    if (request.action === "call" && request.params.id === newId && request.params.method === "media.getDetail" &&
        request.params.args.id === "cancel") {
      intercepted();
      await release;
    }
    await route.fallback();
  };
  await page.route("**/__hpp_test_ipc", delay);
  try {
    await fail(4);
    await Promise.race([blocked, new Promise((_, reject) => setTimeout(() => reject(new Error("missing linked candidate read")), 5000))]);
    await chooseEpisode(page, "old:5");
    const oldFifthPlayed = requests.some(r => r.action === "media.prepare" && r.params.id === oldId && r.params.args.episodeId === "old:5");
    assert(oldFifthPlayed);
    const finishedRequest = page.waitForResponse(response => {
      const request = response.request();
      if (!request.url().endsWith("/__hpp_test_ipc")) return false;
      const r = request.postDataJSON();
      return r.action === "call" && r.params.id === newId && r.params.method === "media.getDetail";
    });
    finishDetail();
    await finishedRequest;
    assert(!targetPrepared("cancel"), "a late linked reply cannot override a new selection");
  } finally {
    finishDetail();
    await page.unroute("**/__hpp_test_ipc", delay);
  }
  report.passed.push("已关联分页来源续播至原位置、歧义需选集、当前零秒优先和切集取消");
}
