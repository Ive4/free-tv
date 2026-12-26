import assert from "node:assert/strict";
import { once } from "node:events";
import { createServer } from "node:http";
import { join } from "node:path";
import { openSettings, openPluginCenter, selectCategorySource } from "./frontend-navigation.mjs";

export async function testSourceManagement({ page, browser, dispatch, base, distributionFiles, output, report }) {
  // Route IPC in-memory locally so the 8-concurrent-probe test isn't capped by Chromium's HTTP/1.1 6-connection limit.
  await page.route("**/__hpp_test_ipc", async route => {
    const response = await dispatch(JSON.parse(route.request().postData()));
    await route.fulfill({ contentType: "application/json", body: JSON.stringify(response) });
  });
  // Leave the Rust host and the TVBox adapter on their normal distribution and call paths.
  const tvbox = { name: "虚构 TVBox 订阅", sites: [{ key: "box", name: "虚构盒子片库", type: 1, api: "./box-api" }] };
  distributionFiles.set("/distribution/box.json", JSON.stringify(tvbox));
  distributionFiles.set("/distribution/box-api", JSON.stringify({
    class: [{ type_id: "1", type_name: "电影" }],
    list: [{ vod_id: "film", vod_name: "山间来信", vod_year: "2026", vod_play_from: "main", vod_play_url: "正片$./health-clip.mp4" }],
    page: 1, pagecount: 1,
  }));
  distributionFiles.set("/distribution/health-clip.mp4", Buffer.from("000000186674797069736f6d0000000169736f6d69736f32", "hex"));
  const makePlugin = (suffix, name, listing, detail = 'return {id,title:"山间来信",playlists:[{id:"main",episodes:[{id:"ep",index:1}]}]};') => 'export const meta={id:"fixture.health-' + suffix + '",name:' + JSON.stringify(name)
    + ',version:"1.0.0",protocol:1,allowInsecureHttp:true,defaultHeaders:{"X-Fixture-Token":"local-fixture"}};export default hg=>({catalog:{getCategories(){return [{id:"1",label:"电影"},{id:"2",label:"剧集"}]},async list(){'
    + listing + '}},search:{search(){return {items:[{id:"letter",title:"山间来信",year:2026,type:"movie"}]}}},'
    + 'media:{getDetail({id}){' + detail + '},resolvePlayback(){return {streams:[{url:'
    + JSON.stringify(base + "/clip.mp4") + ',format:"progressive"}]}}}});';
  const good = 'return {items:[{id:"letter",title:"山间来信",year:2026,type:"movie"}]};';
  const twoTitles = 'return {items:[{id:"letter",title:"山间来信"},{id:"rain",title:"雨落之后"}]};';
  const gone = 'throw new hg.PluginError("UPSTREAM_CHANGED","虚构站点已变化");';
  const group = { name: "虚构 FreeTV 合集", plugins: [
    { id: "fixture.health-good", name: "虚构好片库", version: "1.0.0", url: "./good.js" },
    { id: "fixture.health-gone", name: "虚构旧片库", version: "1.0.0", url: "./gone.js" },
  ] };
  distributionFiles.set("/distribution/group.json", JSON.stringify(group));
  distributionFiles.set("/distribution/good.js", makePlugin("good", "虚构好片库", good));
  distributionFiles.set("/distribution/gone.js", makePlugin("gone", "虚构旧片库", twoTitles, gone));
  async function host(action, params) {
    const result = await dispatch({ action, params: { ...params, requestId: crypto.randomUUID() } });
    assert(result.ok, JSON.stringify(result));
    return result.value;
  }
  for (const [kind, path] of [["hpp", "group.json"], ["tvbox", "box.json"]]) {
    const preview = await host("distribution.preview", { kind, locations: [base + "/distribution/" + path] });
    const selected = preview.items.filter(item => !item.error).map(item => item.key);
    assert.equal(selected.length, kind === "hpp" ? 2 : 1);
    const applied = await host("distribution.apply", { token: preview.token, selected });
    assert(applied.items.every(item => item.plugin), JSON.stringify(applied));
  }
  await page.reload();
  const main = page.getByRole("navigation", { name: "主导航" });
  await openPluginCenter(page);
  await page.getByRole("button", { name: /^已安装.*3/ }).waitFor();
  const groupButton = page.getByRole("button", { name: "虚构 FreeTV 合集", exact: true });
  assert.equal(await groupButton.count(), 1, "Sources from one manifest form one collapsed group");
  await page.getByText(base + "/distribution/box.json", { exact: true }).waitFor();
  assert.equal(await page.getByRole("button", { name: "复制", exact: true }).count(), 0);
  const groupSwitch = page.getByRole("switch", { name: "启用 虚构 FreeTV 合集 插件组", exact: true });
  const singletonSwitch = page.getByRole("switch", { name: "启用 虚构 TVBox 订阅 插件组", exact: true });
  assert.equal(await groupSwitch.count(), 1, "A manifest group has its own switch");
  assert.equal(await singletonSwitch.count(), 1, "A manifest with one installed plugin still has a group switch");
  const waitSwitch = (locator, checked) => locator.and(page.locator(`[aria-checked="${checked}"]`)).waitFor();
  assert.equal(await page.getByRole("button", { name: /查看 虚构好片库/ }).count(), 0);
  await groupButton.click();
  const groupDetail = page.getByRole("region", { name: "分组详情" });
  assert(await groupDetail.isVisible(), "Selecting a group opens its details");
  await groupDetail.getByRole("heading", { name: "虚构 FreeTV 合集", exact: true }).waitFor();
  await groupDetail.getByRole("button", { name: "复制", exact: true }).waitFor();
  await groupDetail.getByRole("button", { name: /^虚构好片库/ }).click();
  const pluginDetail = page.getByRole("region", { name: "插件详情" });
  assert.equal(await pluginDetail.getByRole("textbox", { name: "用于检测的片名", exact: true }).inputValue(), "的,a");
  await pluginDetail.getByRole("button", { name: "测试", exact: true }).click();
  await pluginDetail.getByText("检测完成 1 / 1", { exact: true }).waitFor();
  await pluginDetail.getByRole("button", { name: "查看诊断", exact: true }).click();
  const diagnosis = pluginDetail.getByRole("list", { name: "播放诊断", exact: true });
  await diagnosis.getByText("播放器 · 未执行", { exact: true }).waitFor();
  const checked = async () => (await host("list", {})).filter(plugin => plugin.sourceCheck).map(plugin => plugin.meta.id).sort();
  assert.deepEqual(await checked(), ["fixture.health-good"]);
  await groupButton.click();
  await groupDetail.getByRole("button", { name: "检测", exact: true }).click();
  await groupDetail.getByText("检测完成 2 / 2", { exact: true }).waitFor();
  assert.deepEqual(await checked(), ["fixture.health-gone", "fixture.health-good"]);
  await groupDetail.getByText(base + "/distribution/group.json", { exact: true }).waitFor();
  await groupDetail.getByRole("button", { name: /虚构旧片库.*无效/ }).waitFor();
  const collapseGroup = page.getByRole("button", { name: "收起 虚构 FreeTV 合集", exact: true });
  await collapseGroup.click();
  assert(await groupDetail.isVisible(), "Collapsing members keeps the group details open");
  assert.equal(await page.getByRole("button", { name: /查看 虚构好片库/ }).count(), 0);
  await page.getByRole("button", { name: "展开 虚构 FreeTV 合集", exact: true }).click();
  await page.getByRole("button", { name: /查看 虚构好片库/ }).waitFor();
  const goodSwitch = page.getByRole("switch", { name: "启用 虚构好片库", exact: true });
  const goneSwitch = page.getByRole("switch", { name: "启用 虚构旧片库", exact: true });
  await goneSwitch.click();
  await waitSwitch(goneSwitch, false);
  await groupSwitch.click();
  await waitSwitch(groupSwitch, false);
  assert.equal(await collapseGroup.getAttribute("aria-expanded"), "true", "The group switch does not collapse the group");
  assert(await groupDetail.getByRole("button", { name: "检测", exact: true }).isDisabled(), "A disabled group cannot be checked");
  await waitSwitch(goodSwitch, true);
  await page.getByText("随组停用", { exact: true }).waitFor();
  await goodSwitch.click();
  await waitSwitch(goodSwitch, false);
  await goodSwitch.click();
  await waitSwitch(goodSwitch, true);
  await singletonSwitch.click();
  await waitSwitch(singletonSwitch, false);
  assert((await host("list", {})).every(plugin => !plugin.enabled), "Turning off both groups makes their members unavailable");
  assert(await page.locator(".source-scan-trigger").isDisabled());
  await groupSwitch.click();
  await waitSwitch(groupSwitch, true);
  await waitSwitch(goneSwitch, false);
  assert((await host("list", {})).find(p => p.meta.id === "fixture.health-good").enabled);
  assert(!(await host("list", {})).find(p => p.meta.id === "fixture.health-gone").enabled);
  await goneSwitch.click();
  await waitSwitch(goneSwitch, true);
  await singletonSwitch.click();
  await waitSwitch(singletonSwitch, true);
  await page.locator(".source-scan-trigger").click();
  await page.getByText(/2 可用 · 1 无效/).waitFor();
  const list = await host("list", {});
  assert.equal(list.find(p => p.meta.id === "fixture.health-gone").sourceCheck.state, "unavailable");
  const mark = page.getByRole("button", { name: "标记无效（1）", exact: true });
  await mark.click();
  const markDialog = page.getByRole("dialog", { name: "将片源标记为无效" });
  await markDialog.getByRole("button", { name: "标记无效（1）", exact: true }).click();
  await markDialog.waitFor({ state: "hidden" });
  let invalid = (await host("list", {})).find(p => p.meta.id === "fixture.health-gone");
  assert.equal(invalid.sourceInvalid, true);
  assert.equal(invalid.enabled, true);
  const stateFilter = page.getByRole("combobox", { name: "片源状态", exact: true });
  assert.equal(await stateFilter.inputValue(), "invalid");
  await page.getByRole("button", { name: "撤销", exact: true }).click();
  await mark.waitFor();
  assert.equal((await host("list", {})).find(p => p.meta.id === invalid.meta.id).sourceInvalid, false);
  await mark.click();
  await markDialog.getByRole("button", { name: "标记无效（1）", exact: true }).click();
  await markDialog.waitFor({ state: "hidden" });
  await page.screenshot({ path: join(output, "source-management.png") });

  const phone = await browser.newPage({
    viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true,
    userAgent: "Mozilla/5.0 (Linux; Android 15) AppleWebKit/537.36 Chrome/130.0.0.0 Mobile Safari/537.36",
  });
  try {
    await phone.route("**/__hpp_test_ipc", async route => route.fulfill({ json: await dispatch(JSON.parse(route.request().postData())) }));
    await phone.addInitScript(() => localStorage.setItem("hpp.preferences", JSON.stringify({ homeMode: "multiple", homeIds: [] })));
    await phone.goto(page.url());
    await openPluginCenter(phone);
    const group = phone.getByRole("button", { name: "虚构 FreeTV 合集", exact: true });
    await group.click();
    const detail = phone.getByRole("region", { name: "分组详情" });
    await detail.getByRole("button", { name: "检测", exact: true }).waitFor();
    assert(!(await group.isVisible()), "On mobile the group details replace the roster");
    await phone.getByRole("button", { name: "返回", exact: true }).click();
    await group.waitFor();
  } finally {
    await phone.close();
  }

  await page.getByRole("button", { name: "返回", exact: true }).click();
  await selectCategorySource(page, "虚构好片库");
  const initialViewport = page.viewportSize();
  await page.locator(".category-source-current").click();
  const overview = page.getByRole("dialog", { name: "全部片源", exact: true });
  const tile = overview.getByRole("button", { name: "虚构好片库", exact: true });
  for (const size of [initialViewport, { width: 1920, height: 1080 }, { width: 390, height: 844 }]) {
    await page.setViewportSize(size);
    const [dialogBounds, tileBounds] = await Promise.all([overview.boundingBox(), tile.boundingBox()]);
    const coverage = (dialogBounds.width * dialogBounds.height) / (size.width * size.height);
    assert(coverage >= 2 / 3 && coverage <= 4 / 5, `Source overview covers ${(coverage * 100).toFixed(1)}% at ${size.width}×${size.height}`);
    assert(tileBounds.width >= 120 && tileBounds.height >= 50, "Source tiles have room for reading and tapping");
  }
  await page.setViewportSize(initialViewport);
  const findInOverview = overview.getByRole("button", { name: "搜索片源", exact: true });
  assert.equal(await overview.getByRole("searchbox", { name: "搜索片源名称", exact: true }).count(), 0, "Source search input stays hidden until toggled");
  assert.equal(await page.getByRole("button", { name: "找片源" }).count(), 0);
  await findInOverview.click();
  const filter = overview.getByRole("searchbox", { name: "搜索片源名称", exact: true });
  await filter.fill("虚构好片库");
  await overview.getByRole("button", { name: "虚构盒子片库", exact: true }).waitFor({ state: "hidden" });
  await page.keyboard.press("Escape");
  await filter.waitFor({ state: "hidden" });
  assert(await findInOverview.evaluate(button => button === document.activeElement));
  await findInOverview.click();
  assert.equal(await overview.getByRole("button", { name: /虚构旧片库/ }).count(), 0);
  await filter.fill("虚构旧片库");
  await overview.getByText("没有符合条件的片源。", { exact: true }).waitFor();
  await page.keyboard.press("Escape");
  await page.keyboard.press("Escape");
  await overview.waitFor({ state: "hidden" });
  await page.locator(".category-source-current").click();
  assert.equal(await overview.getByRole("button", { name: /虚构旧片库/ }).count(), 0);
  await overview.getByRole("button", { name: "虚构盒子片库", exact: true }).click();
  await overview.waitFor({ state: "hidden" });
  const currentCategorySource = page.locator(".category-source-name");
  await currentCategorySource.getByText("虚构盒子片库", { exact: true }).waitFor();
  assert.equal(await page.getByRole("checkbox", { name: /显示失效源/ }).count(), 0);

  await main.getByRole("button", { name: "搜索", exact: true }).click();
  assert.equal(await page.locator(".refined-search-sources").getByText("虚构旧片库", { exact: true }).count(), 0);
  await page.getByRole("textbox", { name: "搜索所有插件" }).fill("山间来信");
  await page.locator(".hpp-search").getByRole("button", { name: "搜索", exact: true }).click();
  const merged = page.locator(".legacy-search-poster").filter({ hasText: "山间来信" });
  await merged.filter({ hasText: "TVBox" }).filter({ hasText: "FreeTV" }).waitFor();
  await page.screenshot({ path: join(output, "search-source-labels.png") });
  await merged.click();
  const choice = page.locator(".hpp-source-choice");
  await choice.getByRole("button", { name: /虚构盒子片库.*TVBox/ }).waitFor();
  await choice.getByRole("button", { name: /虚构好片库.*FreeTV/ }).waitFor();
  assert.equal(await choice.getByRole("button", { name: /虚构旧片库/ }).count(), 0);
  await page.screenshot({ path: join(output, "mixed-source-search.png") });

  await page.evaluate(async code => {
    const { pluginCommand } = await import("/src/plugins/client.ts");
    await pluginCommand("import", { code });
  }, makePlugin("gone", "虚构旧片库", good));
  invalid = (await host("list", {})).find(p => p.meta.id === invalid.meta.id);
  assert.equal(invalid.sourceInvalid, true, "Reimport keeps the explicit invalid state");
  assert.equal(invalid.sourceCheck, undefined);
  await openPluginCenter(page);
  await stateFilter.selectOption("invalid");
  await page.getByRole("button", { name: "查看 虚构旧片库 的设置与日志", exact: true }).click();
  await pluginDetail.getByRole("button", { name: "测试", exact: true }).click();
  const restore = pluginDetail.getByRole("button", { name: "恢复启用", exact: true });
  await restore.waitFor();
  assert.equal((await host("list", {})).find(p => p.meta.id === invalid.meta.id).sourceInvalid, true);
  await restore.click();
  await restore.waitFor({ state: "hidden" });
  await page.getByRole("button", { name: "返回", exact: true }).click();
  await selectCategorySource(page, "虚构旧片库");
  await main.getByRole("button", { name: "搜索", exact: true }).click();
  await page.locator(".refined-search-sources").getByText("虚构旧片库", { exact: true }).waitFor();
  await page.evaluate(async id => {
    const { pluginCommand } = await import("/src/plugins/client.ts");
    await pluginCommand("enable", { id, enabled: false });
  }, invalid.meta.id);
  await page.locator(".refined-search-sources").getByText("虚构旧片库", { exact: true }).waitFor({ state: "hidden" });
  await main.getByRole("button", { name: "分类", exact: true }).click();
  await page.locator(".category-source-name").getByText("虚构旧片库", { exact: true }).waitFor({ state: "hidden" });
  await page.locator(".category-source-current").click();
  await overview.getByRole("button", { name: "虚构盒子片库", exact: true }).waitFor();
  assert.equal(await overview.getByRole("button", { name: "虚构旧片库", exact: true }).count(), 0);
  await page.keyboard.press("Escape");
  await overview.waitFor({ state: "hidden" });
  await openSettings(page);
  await page.getByRole("button", { name: "打开", exact: true }).click();
  await page.getByRole("textbox", { name: "媒体地址" }).fill(base + "/distribution/health-clip.mp4");
  await page.getByRole("button", { name: "播放", exact: true }).click();
  const failedPlayer = page.getByRole("region", { name: "媒体播放器" });
  await failedPlayer.getByRole("button", { name: "查看诊断", exact: true }).click();
  const playerDiagnosis = failedPlayer.getByRole("list", { name: "播放诊断", exact: true });
  await playerDiagnosis.getByText("媒体读取 · 通过", { exact: true }).waitFor();
  await playerDiagnosis.getByText("播放器 · 失败", { exact: true }).waitFor();
  await page.evaluate(() => {
    const bridge = window.__TAURI_INTERNALS__;
    const invoke = bridge.invoke.bind(bridge);
    bridge.invoke = (command, args) => {
      if (command !== "export_playback_diagnostics") return invoke(command, args);
      window.exportedDiagnosis = args.requestId;
      return Promise.resolve(true);
    };
  });
  await failedPlayer.getByRole("button", { name: "导出", exact: true }).click();
  await failedPlayer.getByText("诊断文件已保存", { exact: true }).waitFor();
  const exportedRequestId = await page.evaluate(() => window.exportedDiagnosis);
  const savedDiagnosis = await dispatch({ action: "media.diagnosis", params: { requestId: exportedRequestId } });
  assert(savedDiagnosis.ok);
  assert.equal(savedDiagnosis.value.requestId, exportedRequestId);
  assert.equal(savedDiagnosis.value.steps.at(-1).status, "failed");
  report.passed.push("Source diagnosis leaves the player untested, real Chromium rejects a readable invalid MP4 at the player stage");
  report.passed.push("Group and individual scopes, atomic invalidation and undo, category and search exclusion, same-version reimport, successful recheck and explicit recovery");

  for (const plugin of await host("list", {})) await host("remove", { id: plugin.meta.id });
  const probes = [];
  const slow = createServer((_, response) => {
    probes.push(response);
    slow.emit("probe-" + probes.length);
  });
  slow.listen(0, "127.0.0.1");
  try {
    await once(slow, "listening");
    const url = "http://127.0.0.1:" + slow.address().port;
    const slowGroup = { name: "并发检测合集", plugins: [] };
    for (let i = 0; i < 10; i++) {
      const suffix = "scan-" + i;
      const name = "并发检测来源 " + i;
      distributionFiles.set("/distribution/" + suffix + ".js", makePlugin(suffix, name,
        'await hg.http.fetch({url:' + JSON.stringify(url) + ',cache:{ttlSec:0}});' + good));
      slowGroup.plugins.push({ id: "fixture.health-" + suffix, name, version: "1.0.0", url: "./" + suffix + ".js" });
    }
    distributionFiles.set("/distribution/slow.json", JSON.stringify(slowGroup));
    const preview = await host("distribution.preview", { kind: "hpp", locations: [base + "/distribution/slow.json"] });
    const applied = await host("distribution.apply", { token: preview.token, selected: preview.items.map(item => item.key) });
    assert(applied.items.every(item => item.plugin), JSON.stringify(applied));
    await page.reload();
    await openPluginCenter(page);
    await page.getByRole("button", { name: /^已安装.*10/ }).waitFor();
    await Promise.all([
      once(slow, "probe-8", { signal: AbortSignal.timeout(5000) }),
      page.getByRole("button", { name: "检测", exact: true }).click(),
    ]).catch(error => {
      throw new Error(`Expected eight concurrent probes, received ${probes.length}`, { cause: error });
    });
    assert.equal(probes.length, 8, "Eight sources are checked before any upstream response is released");
    const refilled = once(slow, "probe-9", { signal: AbortSignal.timeout(5000) });
    probes[0].end("available");
    await refilled;
    await page.getByRole("button", { name: "停止", exact: true }).click();
    await page.getByText(/已停止 · 1 可用 · 0 无效/).waitFor();
    assert.equal(probes.length, 9, "Stopping leaves the tenth source queued");
    const saved = (await host("list", {})).filter(plugin => plugin.sourceCheck?.state === "available");
    assert.equal(saved.length, 1, "The completed check is retained in the real host after stopping");
    await page.getByRole("button", { name: "返回", exact: true }).click();
    const concurrency = page.getByRole("combobox", { name: "检测并发数", exact: true });
    assert.equal(await concurrency.inputValue(), "8");
    await concurrency.selectOption("2");
    await page.reload();
    await openSettings(page);
    assert.equal(await concurrency.inputValue(), "2");
    await openPluginCenter(page);
    await page.getByRole("button", { name: slowGroup.name, exact: true }).click();
    await Promise.all([
      once(slow, "probe-11", { signal: AbortSignal.timeout(5000) }),
      groupDetail.getByRole("button", { name: "检测", exact: true }).click(),
    ]);
    await groupDetail.getByText("正在检测 2 个", { exact: true }).waitFor({ timeout: 5000 });
    assert.equal(await groupDetail.getByRole("button", { name: /检测中$/ }).count(), 2);
    const nextSlot = once(slow, "probe-12", { signal: AbortSignal.timeout(5000) });
    probes[9].end("available");
    await nextSlot;
    await groupDetail.getByRole("button", { name: "停止检测此组", exact: true }).click();
    await groupDetail.getByText("已停止 · 已检测 1 / 10", { exact: true }).waitFor();
    assert.equal(probes.length, 12, "Three probes start at limit two after one completion and cancellation");
    report.passed.push("Default limit eight, saved limit two on a group run, immediate slot refill, scoped progress and cancellation, and retention of completed results");
  } finally {
    await new Promise(resolve => {
      slow.close(resolve);
      slow.closeAllConnections();
    });
  }

  for (const plugin of await host("list", {})) await host("remove", { id: plugin.meta.id });
  await host("import", { code: makePlugin("healthy", "正常分类源", good) });
  await host("import", {
    code: makePlugin("cat-error", "分类报错源", good)
      .replace(
        'getCategories(){return [{id:"1",label:"电影"},{id:"2",label:"剧集"}]}',
        'getCategories(){throw new hg.PluginError("UPSTREAM_CHANGED","分类接口异常");}',
      )
      .replace(
        'search(){return {items:[{id:"letter",title:"山间来信",year:2026,type:"movie"}]}}',
        'search(){return {items:[]}}',
      ),
  });
  await host("import", { code: makePlugin("cat-empty", "空内容分类源", "return {items:[]};") });
  await page.reload();

  await selectCategorySource(page, "分类报错源");
  await page.getByRole("alert").filter({ hasText: "分类接口异常" }).waitFor();
  const diagnoseButton = page.getByRole("button", { name: "诊断", exact: true });
  const markInvalidButton = page.getByRole("button", { name: "设为无效", exact: true });
  await diagnoseButton.waitFor();
  await markInvalidButton.waitFor();

  await diagnoseButton.click();
  const sourceDiagnosisDialog = page.getByRole("dialog", { name: "片源诊断" });
  await sourceDiagnosisDialog.waitFor();
  await sourceDiagnosisDialog.locator(".source-diagnosis-logs").waitFor();
  await sourceDiagnosisDialog.locator('.source-check-label[data-state="unavailable"]', { hasText: "无效" }).waitFor();
  const evidenceList = sourceDiagnosisDialog.getByRole("list", { name: "诊断证据", exact: true });
  await evidenceList.getByText("分类目录", { exact: true }).waitFor();
  await evidenceList.getByText("分类接口异常", { exact: true }).waitFor();
  await sourceDiagnosisDialog.getByRole("button", { name: "查看诊断", exact: true }).click();
  const diagSteps = sourceDiagnosisDialog.getByRole("list", { name: "播放诊断", exact: true });
  await diagSteps.getByText("插件 · 失败", { exact: true }).waitFor();
  await sourceDiagnosisDialog.locator("summary").filter({ hasText: /^运行日志（\d+）$/ }).waitFor();

  await sourceDiagnosisDialog.getByRole("combobox", { name: "单插件代理访问", exact: true }).selectOption("direct");
  await sourceDiagnosisDialog.getByText("代理设置已保存", { exact: true }).waitFor();
  await sourceDiagnosisDialog.locator(".source-diagnosis-logs").waitFor();
  await sourceDiagnosisDialog.locator('.source-check-label[data-state="unavailable"]', { hasText: "无效" }).waitFor();
  assert.equal((await host("list", {})).find(plugin => plugin.meta.id === "fixture.health-cat-error").proxyMode, "direct");

  const backfillButton = sourceDiagnosisDialog.getByRole("button", { name: "回填修复", exact: true });
  await backfillButton.click();
  const backfillInput = sourceDiagnosisDialog.getByRole("textbox", { name: "AI 修复方案或源码", exact: true });
  await backfillInput.fill(JSON.stringify({
    kind: "code-patch",
    pluginId: "fixture.health-cat-error",
    replacements: [
      { find: 'version:"1.0.0"', replace: 'version:"1.0.1"' },
      {
        find: 'getCategories(){throw new hg.PluginError("UPSTREAM_CHANGED","分类接口异常");}',
        replace: 'getCategories(){return [{id:"1",label:"电影"},{id:"2",label:"剧集"}]}',
      },
    ],
  }));
  await sourceDiagnosisDialog.getByRole("button", { name: "预览", exact: true }).click();
  await sourceDiagnosisDialog.getByText("源码补丁 · v1.0.1", { exact: true }).waitFor();
  await sourceDiagnosisDialog.getByRole("button", { name: "应用", exact: true }).click();
  await sourceDiagnosisDialog.locator(".source-diagnosis-notice").filter({ hasText: "已应用源码补丁" }).waitFor();
  await sourceDiagnosisDialog.locator('.source-check-label[data-state="available"]', { hasText: /可用/ }).waitFor();
  let repairedPlugin = (await host("list", {})).find(plugin => plugin.meta.id === "fixture.health-cat-error");
  assert.equal(repairedPlugin.meta.version, "1.0.1");
  assert.equal(repairedPlugin.canRestore, true);

  await backfillButton.click();
  await sourceDiagnosisDialog.getByRole("button", { name: "恢复旧版", exact: true }).click();
  await sourceDiagnosisDialog.getByText("已恢复上一可用版本", { exact: true }).waitFor();
  await sourceDiagnosisDialog.locator('.source-check-label[data-state="unavailable"]', { hasText: "无效" }).waitFor();
  repairedPlugin = (await host("list", {})).find(plugin => plugin.meta.id === "fixture.health-cat-error");
  assert.equal(repairedPlugin.meta.version, "1.0.0");

  await sourceDiagnosisDialog.getByRole("button", { name: "插件详情", exact: true }).click();
  await sourceDiagnosisDialog.waitFor({ state: "hidden" });
  await pluginDetail.getByRole("heading", { name: /^分类报错源/ }).waitFor();
  await page.getByRole("button", { name: "返回", exact: true }).click();
  await selectCategorySource(page, "分类报错源");
  await page.getByRole("alert").filter({ hasText: "分类接口异常" }).waitFor();

  await markInvalidButton.click();
  await page.locator(".category-source-name").getByText("分类报错源", { exact: true }).waitFor({ state: "hidden" });
  const undoBanner = page.getByRole("status").filter({ hasText: "已将「分类报错源」设为无效" });
  await undoBanner.waitFor();
  let manualErrorPlugin = (await host("list", {})).find(plugin => plugin.meta.id === "fixture.health-cat-error");
  assert.equal(manualErrorPlugin.sourceInvalid, true);
  assert.equal(manualErrorPlugin.enabled, true);

  await undoBanner.getByRole("button", { name: "撤销", exact: true }).click();
  await undoBanner.waitFor({ state: "hidden" });
  await page.locator(".category-source-name").getByText("分类报错源", { exact: true }).waitFor();
  manualErrorPlugin = (await host("list", {})).find(plugin => plugin.meta.id === "fixture.health-cat-error");
  assert.equal(manualErrorPlugin.sourceInvalid, false);

  await markInvalidButton.click();
  await undoBanner.waitFor();
  await page.locator(".category-source-name").getByText("分类报错源", { exact: true }).waitFor({ state: "hidden" });

  await selectCategorySource(page, "空内容分类源");
  await page.getByText("暂无内容", { exact: true }).waitFor();
  await diagnoseButton.waitFor();
  await diagnoseButton.click();
  await sourceDiagnosisDialog.waitFor();
  await sourceDiagnosisDialog.locator(".source-diagnosis-logs").waitFor();
  await sourceDiagnosisDialog.locator('.source-check-label[data-state="available"]', { hasText: /可用/ }).waitFor();
  await sourceDiagnosisDialog.getByRole("button", { name: "设为无效", exact: true }).click();
  await sourceDiagnosisDialog.waitFor({ state: "hidden" });
  await page.locator(".category-source-name").getByText("空内容分类源", { exact: true }).waitFor({ state: "hidden" });
  await page.locator(".category-source-name").getByText("正常分类源", { exact: true }).waitFor();

  await main.getByRole("button", { name: "搜索", exact: true }).click();
  await page.locator(".refined-search-sources").getByText("正常分类源", { exact: true }).waitFor();
  assert.equal(await page.locator(".refined-search-sources").getByText("分类报错源", { exact: true }).count(), 0);
  assert.equal(await page.locator(".refined-search-sources").getByText("空内容分类源", { exact: true }).count(), 0);

  await openPluginCenter(page);
  await stateFilter.selectOption("invalid");
  await page.getByRole("button", { name: "查看 分类报错源 的设置与日志", exact: true }).waitFor();
  await page.getByRole("button", { name: "查看 空内容分类源 的设置与日志", exact: true }).waitFor();
  await stateFilter.selectOption("all");

  const makeGoodVersion = version => makePlugin("good", "虚构好片库", good).replace('"1.0.0"', JSON.stringify(version));
  const makeGroupVersion = version => JSON.stringify({
    name: "虚构 FreeTV 合集",
    plugins: [
      { id: "fixture.health-good", name: "虚构好片库", version, url: "./good.js" },
      { id: "fixture.health-gone", name: "虚构旧片库", version: "1.0.0", url: "./gone.js" },
    ],
  });
  distributionFiles.set("/distribution/group.json", makeGroupVersion("1.0.0"));
  distributionFiles.set("/distribution/good.js", makeGoodVersion("1.0.0"));
  const updatePreview = await host("distribution.preview", { kind: "hpp", locations: [base + "/distribution/group.json"] });
  const updateApplied = await host("distribution.apply", {
    token: updatePreview.token,
    selected: updatePreview.items.filter(item => !item.error).map(item => item.key),
  });
  assert(updateApplied.items.every(item => item.plugin), JSON.stringify(updateApplied));
  await page.reload();
  await openPluginCenter(page);

  distributionFiles.set("/distribution/group.json", makeGroupVersion("1.1.0"));
  distributionFiles.set("/distribution/good.js", makeGoodVersion("1.1.0"));
  await groupButton.click();
  await groupDetail.getByRole("button", { name: /^虚构好片库/ }).click();
  await pluginDetail.getByRole("button", { name: "检查更新", exact: true }).click();
  await pluginDetail.getByText("发现新版本 v1.1.0", { exact: true }).waitFor();
  await pluginDetail.getByRole("button", { name: "更新 v1.1.0", exact: true }).click();
  await pluginDetail.getByText("已更新到最新版本", { exact: true }).waitFor();
  assert.equal((await host("list", {})).find(plugin => plugin.meta.id === "fixture.health-good").meta.version, "1.1.0");

  distributionFiles.set("/distribution/group.json", makeGroupVersion("1.2.0"));
  distributionFiles.set("/distribution/good.js", makeGoodVersion("1.2.0"));
  await groupButton.click();
  await groupDetail.getByRole("button", { name: "检查更新", exact: true }).click();
  await groupDetail.getByText("发现 1 个插件有更新", { exact: true }).waitFor();
  await groupDetail.getByRole("button", { name: "更新（1）", exact: true }).click();
  await groupDetail.getByText("已更新到最新版本", { exact: true }).waitFor();
  assert.equal((await host("list", {})).find(plugin => plugin.meta.id === "fixture.health-good").meta.version, "1.2.0");

  distributionFiles.set("/distribution/group.json", makeGroupVersion("1.3.0"));
  distributionFiles.set("/distribution/good.js", makeGoodVersion("1.3.0"));
  await page.locator(".source-update-trigger").click();
  await page.locator(".plugin-update-banner").getByText("1 个插件有更新", { exact: true }).waitFor();
  await page.getByRole("button", { name: "全部更新（1）", exact: true }).click();
  await page.locator(".plugin-update-banner").getByText("已更新到最新版本", { exact: true }).waitFor();
  assert.equal((await host("list", {})).find(plugin => plugin.meta.id === "fixture.health-good").meta.version, "1.3.0");

  report.passed.push("Category errors and empty listings can be manually marked invalid with immediate undo and sync to Search and Plugin Center");
  report.passed.push("Installed plugin detail, group detail, and toolbar expose single-plugin, group, and batch update check and install entries");
}
