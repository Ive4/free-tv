import assert from "node:assert/strict";
import { importTab, installedTab, openPluginCenter } from "./frontend-navigation.mjs";

function makePlugin(id, name, version, base, withMedia) {
  if (withMedia) {
    return `
      export const meta = {
        id: ${JSON.stringify(id)},
        name: ${JSON.stringify(name)},
        version: ${JSON.stringify(version)},
        protocol: 1,
        allowInsecureHttp: true,
        defaultHeaders: { "X-Fixture-Token": "local-fixture" },
      };
      const base = ${JSON.stringify(base)};
      export default () => ({
        search: {
          search() {
            return { items: [{ id: "upd-movie", title: "更新测试影片", type: "short" }], next: null };
          },
        },
        media: {
          getDetail({ id }) {
            return {
              id,
              title: "更新测试影片",
              playlists: [{ id: "main", episodes: [{ id: "ep1", index: 1, label: "第一集" }] }],
            };
          },
          resolvePlayback() {
            return { streams: [{ url: base + "/clip.mp4?v=${version}", format: "progressive", label: "MP4" }] };
          },
        },
      });
    `;
  }
  return `
    export const meta = {
      id: ${JSON.stringify(id)},
      name: ${JSON.stringify(name)},
      version: ${JSON.stringify(version)},
      protocol: 1,
    };
    export default () => ({
      media: {
        getDetail({ id }) {
          return { id, title: ${JSON.stringify(name)}, playlists: [{ id: "main", episodes: [] }] };
        },
        resolvePlayback() {
          return { streams: [] };
        },
      },
    });
  `;
}

function setManifest(distributionFiles, base, versionA, versionB) {
  distributionFiles.set("/distribution/upd/manifest.json", JSON.stringify({
    name: "更新测试插件集",
    plugins: [
      { id: "fixture.upd-a", name: "更新测试源 A", version: versionA, url: "a.js" },
      { id: "fixture.upd-b", name: "更新测试源 B", version: versionB, url: "b.js" },
    ],
  }));
  distributionFiles.set("/distribution/upd/a.js", makePlugin("fixture.upd-a", "更新测试源 A", versionA, base, true));
  distributionFiles.set("/distribution/upd/b.js", makePlugin("fixture.upd-b", "更新测试源 B", versionB, base, false));
}

export async function testPluginUpdates({ page, browser, connectPage, dispatch, base, ui, distributionFiles, distributionRequests, report }) {
  setManifest(distributionFiles, base, "1.0.0", "1.0.0");

  // Disable startup auto-check so manual test counts stay deterministic.
  const initPolicy = await dispatch({ action: "updates.policy.set", params: { checkOnStartup: false, autoInstall: false } });
  assert(initPolicy.ok, JSON.stringify(initPolicy));

  // Initial import of 2 plugins sharing one manifest.
  await openPluginCenter(page);
  await importTab(page, "FreeTV 插件");
  await page.getByRole("textbox", { name: "来源地址", exact: true }).fill(`${base}/distribution/upd/manifest.json`);
  await page.getByRole("button", { name: "读取", exact: true }).click();
  await page.getByRole("heading", { name: "更新测试插件集", exact: true }).waitFor();
  await page.getByRole("button", { name: "导入所选（2）", exact: true }).click();
  await page.getByRole("region", { name: "插件导入结果" }).waitFor();

  const initialList = await dispatch({ action: "list", params: {} });
  assert(initialList.ok, JSON.stringify(initialList));
  const initA = initialList.value.find(p => p.meta.id === "fixture.upd-a");
  const initB = initialList.value.find(p => p.meta.id === "fixture.upd-b");
  assert.equal(initA?.meta.version, "1.0.0");
  assert.equal(initA?.status, "ready");
  assert.equal(initB?.meta.version, "1.0.0");
  assert.equal(initB?.status, "ready");

  // Flow A: Manual update check, shared-manifest deduplication, PluginUpdateToast, and background install (v1.0.0 -> v1.1.0).
  setManifest(distributionFiles, base, "1.1.0", "1.1.0");
  await installedTab(page);
  const manifestBefore = distributionRequests.filter(r => r.path === "/distribution/upd/manifest.json").length;
  await page.locator(".source-update-trigger").click();
  const toast = page.locator(".hpp-update-toast");
  await toast.filter({ hasText: "更新检查完成" }).filter({ hasText: "发现 2 个插件有更新" }).waitFor({ timeout: 10000 });
  const manifestAfter = distributionRequests.filter(r => r.path === "/distribution/upd/manifest.json").length;
  assert.equal(manifestAfter - manifestBefore, 1, `expected shared-manifest deduplication (1 fetch), got ${manifestAfter - manifestBefore}`);

  await toast.getByRole("button", { name: "后台更新", exact: true }).click();
  await toast.filter({ hasText: "插件更新完成" }).filter({ hasText: "已更新 2 个插件" }).waitFor({ timeout: 10000 });

  const afterA = await dispatch({ action: "list", params: {} });
  assert(afterA.ok, JSON.stringify(afterA));
  assert.equal(afterA.value.find(p => p.meta.id === "fixture.upd-a")?.meta.version, "1.1.0");
  assert.equal(afterA.value.find(p => p.meta.id === "fixture.upd-b")?.meta.version, "1.1.0");
  assert.equal(afterA.value.find(p => p.meta.id === "fixture.upd-a")?.status, "ready");
  assert.equal(afterA.value.find(p => p.meta.id === "fixture.upd-b")?.status, "ready");

  // Flow B: Deferred update while playing + automatic install on playback idle (v1.1.0 -> v1.2.0).
  const autoPolicy = await dispatch({ action: "updates.policy.set", params: { checkOnStartup: false, autoInstall: true } });
  assert(autoPolicy.ok, JSON.stringify(autoPolicy));
  await page.reload();
  setManifest(distributionFiles, base, "1.2.0", "1.2.0");

  await page.getByRole("navigation", { name: "主导航" }).getByRole("button", { name: "搜索", exact: true }).click();
  const searchBox = page.getByRole("textbox", { name: "搜索所有插件" });
  await searchBox.fill("更新测试");
  await searchBox.press("Enter");
  await page.getByRole("button", { name: /更新测试影片/ }).click();
  await page.getByRole("dialog", { name: "作品详情" }).getByRole("button", { name: "第一集", exact: true }).click();
  await page.waitForFunction(() => (document.querySelector("video")?.currentTime ?? 0) > 0.2, null, { timeout: 12000 });

  const adminPage = await browser.newPage({ viewport: { width: 1180, height: 820 } });
  try {
    await connectPage(adminPage);
    await adminPage.goto(`${ui}tests/plugins.html`);
    await openPluginCenter(adminPage);
    await installedTab(adminPage);
    await adminPage.locator(".source-update-trigger").click();
    const adminToast = adminPage.locator(".hpp-update-toast");
    await adminToast.filter({ hasText: "更新检查完成" }).filter({ hasText: "发现 2 个插件有更新" }).waitFor({ timeout: 10000 });
    await adminToast.getByRole("button", { name: "后台更新", exact: true }).click();
    await adminToast.filter({ hasText: "插件更新完成" }).filter({ hasText: "已更新 1 个插件 · 1 个将在播放结束后安装" }).waitFor({ timeout: 10000 });

    const duringPlayback = await dispatch({ action: "list", params: {} });
    assert(duringPlayback.ok, JSON.stringify(duringPlayback));
    assert.equal(duringPlayback.value.find(p => p.meta.id === "fixture.upd-b")?.meta.version, "1.2.0");
    assert.equal(duringPlayback.value.find(p => p.meta.id === "fixture.upd-a")?.meta.version, "1.1.0");

    // Verify playing video on `page` continues uninterrupted.
    const t0 = await page.locator("video").evaluate(v => ({ paused: v.paused, time: v.currentTime }));
    assert.equal(t0.paused, false);
    await new Promise(resolve => setTimeout(resolve, 450));
    const t1 = await page.locator("video").evaluate(v => ({ paused: v.paused, time: v.currentTime }));
    assert.equal(t1.paused, false);
    assert(t1.time > t0.time, `expected playback to continue uninterrupted (${t0.time} -> ${t1.time})`);

    // Verify deferred notice in admin detail view.
    await adminPage.getByRole("searchbox", { name: "查找来源或订阅", exact: true }).fill("更新测试源 A");
    await adminPage.getByRole("button", { name: /查看 更新测试源 A 的设置与日志/ }).click();
    await adminPage.locator(".plugin-maintenance-status").filter({ hasText: "发现新版本 v1.2.0（将在播放结束后安装）" }).waitFor();

    // Refresh updates state on `page` so its HostContext hpp.playback.idle listener is armed, then exit player.
    await page.evaluate(() => window.dispatchEvent(new Event("hpp.updates.changed")));
    await new Promise(resolve => setTimeout(resolve, 250));
    await page.getByRole("button", { name: "返回", exact: true }).click();

    const deadline = Date.now() + 12000;
    let updatedA = null;
    while (Date.now() < deadline) {
      const list = await dispatch({ action: "list", params: {} });
      updatedA = list.value?.find(p => p.meta.id === "fixture.upd-a");
      if (updatedA?.meta.version === "1.2.0") break;
      await new Promise(resolve => setTimeout(resolve, 250));
    }
    assert.equal(updatedA?.meta.version, "1.2.0", "expected deferred plugin to auto-install after playback ended");
    assert.equal(updatedA?.status, "ready");

    // Flow C: Single-plugin check update & dismiss/ignore flow (v1.2.0 -> v1.3.0 for upd-b).
    setManifest(distributionFiles, base, "1.2.0", "1.3.0");
    await adminPage.getByRole("searchbox", { name: "查找来源或订阅", exact: true }).fill("更新测试源 B");
    await adminPage.getByRole("button", { name: /查看 更新测试源 B 的设置与日志/ }).click();
    const detail = adminPage.locator(".refined-plugin-detail");
    await detail.getByRole("button", { name: "检查更新", exact: true }).click();
    await detail.locator(".plugin-maintenance-status").filter({ hasText: "发现新版本 v1.3.0" }).waitFor({ timeout: 10000 });
    await detail.getByRole("button", { name: "忽略", exact: true }).click();
    await detail.locator(".plugin-maintenance-status").filter({ hasText: "发现新版本 v1.3.0" }).waitFor({ state: "detached" });

    const updState = await dispatch({ action: "updates.state", params: {} });
    assert(updState.ok, JSON.stringify(updState));
    const noticeB = updState.value.items.find(item => item.id === "fixture.upd-b");
    assert(!noticeB || !["available", "deferred"].includes(noticeB.status), `expected dismissed update not pending, got ${JSON.stringify(noticeB)}`);

    report.passed.push("Plugin updates E2E: shared-manifest deduplication, PluginUpdateToast check & background install, deferred update while playing with auto-install on playback idle, and single-plugin dismiss/ignore");
  } finally {
    await adminPage.close().catch(() => {});
  }
}
