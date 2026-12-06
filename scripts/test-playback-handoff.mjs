import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { join } from "node:path";

const androidAgent = "Mozilla/5.0 (Linux; Android 13) AppleWebKit/537.36 Chrome/130.0.0.0 Safari/537.36";
const target = { pluginId: "fixture.local", mediaId: "one", playlistId: "main",
  episodeId: "progressive", positionSec: 2 };

export async function testTvPlaybackHandoff({ browser, connectPage, dispatch, base, ui, root, report }) {
  const pagedTarget = { ...target, episodeId: "paged-actual" };
  const code = (await readFile(join(root, "tests/fixtures/plugin-local.js"), "utf8"))
    .replaceAll("__FIXTURE_BASE__", base)
    .replace('    media:{', '    media:{listEpisodes(){return {items:[{id:"paged-actual",index:5},{id:"locked",index:6,locked:true}],next:"next"}} ,')
    .replace('label:"备用流测试"}]}]};},', 'label:"备用流测试"}],next:"next"}]};},');
  assert((await dispatch({ action: "import", params: { code } })).ok);
  await dispatch({ action: "library.put", params: { pluginId: target.pluginId, item: {id:"one", title:"本地虚构影院"} } });
  await dispatch({ action: "library.progress.set", params: { ...pagedTarget, positionSec: 4 } });
  const tv = await browser.newPage({ userAgent: androidAgent + " HGhubTV", viewport: { width: 1280, height: 720 } });
  await connectPage(tv);
  await tv.addInitScript(() => {
    localStorage.setItem("hpp.preferences", JSON.stringify({ homeMode: "multiple", homeIds: [], autoNext: false }));
    localStorage.setItem("hghub.tvRemoteEnabled", "true");
  });
  await tv.goto(ui + "tests/plugins.html");
  await tv.evaluate(() => {
    const bridge = window.__TAURI_INTERNALS__;
    const invoke = bridge.invoke.bind(bridge);
    const connection = { kind:"app", id:"12594d9b-a7b4-4cfc-b660-9b010e344a89", name:"手机", install:"phone", startedAt:0 };
    let pending = null;
    let active = null;
    let id = 0;
    window.handoffFixture = {
      events: [], ready: false,
      send(target) {
        id++;
        active = { ...connection, connectionId: connection.id, requestId:id, phase:"resolving" };
        pending = { ticket:String(id), requestId:id, action:{ kind:"startPlaybackHandoff", target } };
      },
      confirm() {
        pending = { ticket:"remote-confirm", requestId:++id, action:{ kind:"confirm" } };
      },
    };
    bridge.invoke = async (name, args) => {
      if (name === "tv_remote_start" || name === "tv_remote_finish") return null;
      if (name === "tv_remote_poll") {
        window.handoffFixture.ready = args.handoffReady;
        const item = pending;
        pending = null;
        return { connection, pending:item, phones:[], approval:null, playbackId:null, activeHandoff:active };
      }
      if (name === "tv_remote_handoff_update") {
        window.handoffFixture.events.push(args.event.kind);
        window.handoffFixture.last = args;
        if (["playing","cancel","fail"].includes(args.event.kind)) active = null;
        return true;
      }
      return invoke(name, args);
    };
  });
  await tv.waitForFunction(() => window.handoffFixture.ready);
  await tv.evaluate(target => window.handoffFixture.send(target), pagedTarget);
  await tv.waitForFunction(() => window.handoffFixture.events.includes("playing"), null, { timeout: 7000 })
    .catch(async cause => { throw new Error(JSON.stringify(await tv.evaluate(() => ({
      last: window.handoffFixture.last, events: window.handoffFixture.events,
      video: [...document.querySelectorAll("video")].map(v=>({ready:v.readyState, paused:v.paused, time:v.currentTime})),
      text: document.body.innerText.slice(-1200),
    }))), {cause}); });
  const video = tv.locator("[data-route-surface=true] video");
  const position = await video.evaluate(v => v.currentTime);
  assert(position >= 2 && position < 4, "TV starts at the phone playhead before its saved history");
  const { value: saved } = await dispatch({ action:"library.get", params: { pluginId:target.pluginId, mediaId:target.mediaId } });
  assert.equal(saved.lastProgress.episodeId, "paged-actual");
  await tv.evaluate(target => window.handoffFixture.send(target), { ...target, positionSec: 0 });
  const prompt = tv.getByRole("alertdialog", { name: "在电视上继续看" });
  const cancel = prompt.getByRole("button", { name: "取消", exact: true });
  await cancel.waitFor();
  assert(await cancel.evaluate(el => el === document.activeElement));
  await tv.evaluate(() => window.handoffFixture.confirm());
  await tv.waitForFunction(() => window.handoffFixture.events.includes("confirm"));
  assert(await prompt.isVisible());
  await tv.keyboard.press("Enter");
  await prompt.waitFor({ state: "hidden" });
  assert.deepEqual(await tv.evaluate(() => window.handoffFixture.events), ["start","playing","confirm","cancel"]);
  await tv.evaluate(target => window.handoffFixture.send(target), { ...target, episodeId: "unknown" });
  await tv.waitForFunction(() => window.handoffFixture.last?.event.reason === "episodeUnavailable");
  assert.equal(await prompt.count(), 0);
  await tv.evaluate(target => window.handoffFixture.send(target), { ...target, episodeId: "locked" });
  await tv.waitForFunction(() => window.handoffFixture.events.filter(event => event === "fail").length === 2);
  assert.equal(await prompt.count(), 0);
  await tv.close();
  report.passed.push("Android TV resumes exact phone position; active viewing needs local approval");
}
