import assert from "node:assert/strict";
import http from "node:http";
import net from "node:net";
import { openSettings, selectCategorySource } from "./frontend-navigation.mjs";

function startConnectProxy() {
  const sockets = new Set();
  const state = { hits: 0, targets: [] };
  const track = socket => {
    sockets.add(socket);
    const remove = () => sockets.delete(socket);
    socket.once("close", remove);
    socket.once("error", remove);
  };

  const server = http.createServer();
  server.on("connection", track);
  server.on("connect", (req, clientSocket, head) => {
    state.hits += 1;
    state.targets.push(req.url ?? "");
    track(clientSocket);

    let targetUrl;
    try {
      targetUrl = new URL(`http://${req.url}`);
    } catch {
      clientSocket.destroy();
      return;
    }

    const upstreamSocket = net.connect(Number(targetUrl.port), targetUrl.hostname, () => {
      clientSocket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
      if (head.length) upstreamSocket.write(head);
      upstreamSocket.pipe(clientSocket);
      clientSocket.pipe(upstreamSocket);
    });
    track(upstreamSocket);

    const closeBoth = () => {
      upstreamSocket.destroy();
      clientSocket.destroy();
    };
    upstreamSocket.on("error", closeBoth);
    clientSocket.on("error", closeBoth);
  });

  return new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      server.removeListener("error", reject);
      const { port } = server.address();
      resolve({
        port,
        state,
        reset() {
          state.hits = 0;
          state.targets.length = 0;
        },
        close() {
          for (const socket of sockets) socket.destroy();
          sockets.clear();
          return new Promise(done => server.close(() => done()));
        },
      });
    });
  });
}

async function reserveClosedPort() {
  const listener = net.createServer();
  await new Promise((resolve, reject) => {
    listener.once("error", reject);
    listener.listen(0, "127.0.0.1", resolve);
  });
  const { port } = listener.address();
  await new Promise(resolve => listener.close(() => resolve()));
  return port;
}

async function openPlayerProxyPanel(page) {
  const player = page.locator(".hg-player-ui:visible");
  await player.hover();
  await player.getByRole("button", { name: "更多", exact: true }).click();
  await player.locator(".hg-more-menu").getByRole("button", { name: "代理设置", exact: true }).click();
  const panel = page.getByRole("complementary", { name: "代理设置", exact: true });
  await panel.waitFor();
  return panel;
}

export async function testBuiltinProxy({ page, dispatch, base, upstream, report }) {
  const initial = await dispatch({ action: "proxy.get", params: {} });
  assert(initial.ok, JSON.stringify(initial));
  assert.equal(initial.value.builtinAvailable, true, "dev_host must be built with --features builtin-proxy");

  const proxyA = await startConnectProxy();
  const proxyB = await startConnectProxy();
  const proxyC = await startConnectProxy();
  const closedPort = await reserveClosedPort();

  try {
    // Sub-flow A: Base64 link import, HTTP subscription rejection, and removal on save.
    await openSettings(page);
    const openProxyDialog = () => page.getByRole("button", { name: /代理访问/ }).click();
    const dialog = page.getByRole("dialog", { name: "代理访问", exact: true });

    const links = Buffer.from("trojan://fixture@127.0.0.1:9?sni=edge.test#main").toString("base64");
    await page.evaluate(data => { window.__HPP_TEST_PROXY_YAML__ = data; }, links);
    await openProxyDialog();
    await dialog.getByRole("button", { name: "内置代理", exact: true }).click();
    await dialog.getByRole("button", { name: "导入文件", exact: true }).click();
    await dialog.getByLabel("GLOBAL 节点", { exact: true }).selectOption("main");
    await dialog.getByLabel("默认选路", { exact: true }).selectOption("auto");
    await dialog.getByRole("button", { name: "保存", exact: true }).click();
    await dialog.waitFor({ state: "detached" });

    await openProxyDialog();
    await dialog.getByRole("button", { name: "添加订阅", exact: true }).click();
    await dialog.getByRole("textbox", { name: "订阅地址", exact: true }).fill(`${base}/proxy.yaml`);
    await dialog.getByRole("button", { name: "导入", exact: true }).click();
    await dialog.getByRole("alert").filter({ hasText: "代理订阅必须使用 HTTPS" }).waitFor();
    await dialog.getByRole("button", { name: "取消", exact: true }).click();
    await dialog.getByRole("button", { name: "移除配置", exact: true }).click();
    await dialog.getByRole("button", { name: "移除", exact: true }).click();
    await dialog.getByRole("button", { name: "保存", exact: true }).click();
    await dialog.waitFor({ state: "detached" });

    const afterRemove = await dispatch({ action: "proxy.get", params: {} });
    assert(afterRemove.ok, JSON.stringify(afterRemove));
    assert.equal(afterRemove.value.profile, null);
    assert.equal(afterRemove.value.source, "system");

    // Sub-flow B: Concord YAML import, node latency test, draft connection test, and persistence.
    const yaml = [
      "mode: rule",
      "proxies:",
      `  - { name: ProxyA, type: http, server: 127.0.0.1, port: ${proxyA.port} }`,
      `  - { name: ProxyB, type: http, server: 127.0.0.1, port: ${proxyB.port} }`,
      `  - { name: Broken, type: http, server: 127.0.0.1, port: ${closedPort} }`,
      "proxy-groups:",
      `  - { name: Proxy, type: select, url: ${base}/, proxies: [ProxyA, ProxyB, Broken] }`,
      "rules:",
      "  - 'MATCH,Proxy'",
    ].join("\n");
    await page.evaluate(data => { window.__HPP_TEST_PROXY_YAML__ = data; }, yaml);

    await openProxyDialog();
    await dialog.getByRole("button", { name: "内置代理", exact: true }).click();
    await dialog.getByRole("button", { name: "导入文件", exact: true }).click();
    await dialog.getByLabel("Proxy 节点", { exact: true }).waitFor();

    await dialog.getByRole("button", { name: "测试节点", exact: true }).click();
    const itemA = dialog.locator(".hg-proxy-node-item").filter({ hasText: "ProxyA" });
    const itemB = dialog.locator(".hg-proxy-node-item").filter({ hasText: "ProxyB" });
    const itemBroken = dialog.locator(".hg-proxy-node-item").filter({ hasText: "Broken" });
    await itemA.filter({ hasText: /\d+\s*ms/ }).waitFor({ timeout: 10000 });
    await itemB.filter({ hasText: /\d+\s*ms/ }).waitFor({ timeout: 10000 });
    await itemBroken.and(dialog.locator('[data-state="fail"]')).waitFor({ timeout: 10000 });

    await dialog.getByRole("button", { name: /仅看可用/ }).click();
    assert.equal(await itemBroken.count(), 0);
    assert.equal(await itemA.count(), 1);
    assert.equal(await itemB.count(), 1);

    await itemA.click();
    await dialog.getByLabel("默认选路", { exact: true }).selectOption("proxy");

    proxyA.reset();
    proxyB.reset();
    await dialog.getByLabel("测试地址", { exact: true }).fill(`${base}/`);
    await dialog.getByRole("button", { name: "测试连接", exact: true }).click();
    await dialog.locator('.hg-proxy-status[data-result="success"]').filter({ hasText: "内置代理" }).waitFor({ timeout: 10000 });
    assert(proxyA.state.hits >= 1, `expected draft test through ProxyA, got hits=${proxyA.state.hits}`);
    assert.equal(proxyB.state.hits, 0, `expected zero draft test hits on ProxyB, got ${proxyB.state.hits}`);

    await dialog.getByRole("button", { name: "保存", exact: true }).click();
    await dialog.waitFor({ state: "detached" });
    await page.reload();

    const persisted = await dispatch({ action: "proxy.get", params: {} });
    assert(persisted.ok, JSON.stringify(persisted));
    assert.equal(persisted.value.source, "builtin");
    assert.equal(persisted.value.policy, "proxy");
    assert.equal(persisted.value.profile?.nodes?.Proxy, "ProxyA");

    // Sub-flow C: Real plugin search + real H.264 MP4 decoding through Concord ProxyA.
    const fixturePlugin = `
      export const meta = {
        id: "fixture.concord-e2e",
        name: "Concord 代理测试源",
        version: "1.0.0",
        protocol: 1,
        allowInsecureHttp: true,
        defaultHeaders: { "X-Fixture-Token": "local-fixture" },
      };
      const base = ${JSON.stringify(base)};
      export default hg => {
        const resolveCounts = {};
        return {
        catalog: {
          getCategories() {
            return [{ id: "all", label: "全部" }];
          },
          async list() {
            return (await hg.http.fetch({
              url: base + "/search",
              query: { query: "Concord" },
              headers: { "X-Fixture-Token": "local-fixture" },
              responseType: "json",
            })).data;
          },
        },
        search: {
          async search({ query }) {
            return (await hg.http.fetch({
              url: base + "/search",
              query: { query },
              headers: { "X-Fixture-Token": "local-fixture" },
              responseType: "json",
            })).data;
          },
        },
        media: {
          getDetail({ id }) {
            return {
              id,
              title: "Concord 代理测试影片",
              playlists: [{
                id: "main",
                episodes: [
                  { id: "ep1", index: 1, label: "代理验证" },
                  { id: "ep-accel", index: 2, label: "加速大文件" },
                ],
              }],
            };
          },
          resolvePlayback({ episodeId, reason }) {
            const path = episodeId === "ep-accel" ? "/accel-clip.mp4" : "/clip.mp4";
            const r = reason === "preload"
              ? "preload"
              : (resolveCounts[episodeId] = (resolveCounts[episodeId] || 0) + 1);
            return {
              streams: [{
                url: base + path + "?ep=" + episodeId + "&r=" + r,
                format: "progressive",
                label: "MP4",
              }],
            };
          },
        },
        };
      };
    `;
    const imported = await dispatch({ action: "import", params: { code: fixturePlugin } });
    assert.equal(imported.value?.status, "ready", JSON.stringify(imported));

    await page.reload();
    proxyA.reset();
    proxyB.reset();
    await page.getByRole("navigation", { name: "主导航" }).getByRole("button", { name: "搜索", exact: true }).click();
    const searchBox = page.getByRole("textbox", { name: "搜索所有插件" });
    await searchBox.fill("Concord");
    await searchBox.press("Enter");
    await page.getByRole("button", { name: /合成影像/ }).click();
    await page.getByRole("dialog", { name: "作品详情" }).getByRole("button", { name: "代理验证", exact: true }).click();
    await page.waitForFunction(() => (document.querySelector("video")?.currentTime ?? 0) > 0.2, null, { timeout: 12000 });
    assert(proxyA.state.hits > 0, `expected ProxyA traffic for ep1, got ${proxyA.state.hits}`);
    assert.equal(proxyB.state.hits, 0, `expected zero ProxyB traffic for ep1, got ${proxyB.state.hits}`);
    assert(upstream.some(req => req.url === "/clip.mp4?ep=ep1&r=1"), "expected upstream request for ep1&r=1");

    // Sub-flow D: Live node switch (ProxyA -> ProxyB) in Player Proxy Panel + reload playback.
    const proxyPanel = await openPlayerProxyPanel(page);
    await Promise.all([
      page.waitForResponse(response => response.url().endsWith("/__hpp_test_ipc")
        && response.request().postDataJSON()?.action === "proxy.set"
        && response.status() === 200),
      proxyPanel.getByLabel("Proxy 节点", { exact: true }).selectOption("ProxyB"),
    ]);
    const afterSwitch = await dispatch({ action: "proxy.get", params: {} });
    assert(afterSwitch.ok, JSON.stringify(afterSwitch));
    assert.equal(afterSwitch.value.profile?.nodes?.Proxy, "ProxyB");

    proxyA.reset();
    proxyB.reset();
    let prevSrc = await page.locator("video").getAttribute("src");
    await proxyPanel.getByRole("button", { name: "重新加载播放", exact: true }).click();
    await page.waitForFunction(previous => {
      const video = document.querySelector("video");
      return video?.getAttribute("src") !== previous && video.currentTime > 0.2;
    }, prevSrc, { timeout: 12000 });
    assert(proxyB.state.hits > 0, `expected ProxyB traffic for ep1&r=2, got ${proxyB.state.hits}`);
    assert.equal(proxyA.state.hits, 0, `expected zero ProxyA traffic for ep1&r=2, got ${proxyA.state.hits}`);
    assert(upstream.some(req => req.url === "/clip.mp4?ep=ep1&r=2"), "expected upstream request for ep1&r=2");

    // Sub-flow E: Per-plugin "direct" override bypasses Concord.
    await Promise.all([
      page.waitForResponse(response => response.url().endsWith("/__hpp_test_ipc")
        && response.request().postDataJSON()?.action === "proxy.plugin.set"
        && response.status() === 200),
      proxyPanel.getByRole("combobox", { name: "当前片源代理", exact: true }).selectOption("direct"),
    ]);

    const beforeA = proxyA.state.hits;
    const beforeB = proxyB.state.hits;
    prevSrc = await page.locator("video").getAttribute("src");
    await proxyPanel.getByRole("button", { name: "重新加载播放", exact: true }).click();
    await page.waitForFunction(previous => {
      const video = document.querySelector("video");
      return video?.getAttribute("src") !== previous && video.currentTime > 0.2;
    }, prevSrc, { timeout: 12000 });
    assert.equal(proxyA.state.hits, beforeA, `expected ProxyA untouched on direct override (${beforeA} -> ${proxyA.state.hits})`);
    assert.equal(proxyB.state.hits, beforeB, `expected ProxyB untouched on direct override (${beforeB} -> ${proxyB.state.hits})`);
    assert(upstream.some(req => req.url === "/clip.mp4?ep=ep1&r=3"), "expected upstream request for ep1&r=3");

    // Sub-flow F: Multi-profile Concord management (add 2nd profile, rename, switch in Player Proxy Panel, delete one).
    await Promise.all([
      page.waitForResponse(response => response.url().endsWith("/__hpp_test_ipc")
        && response.request().postDataJSON()?.action === "proxy.plugin.set"
        && response.status() === 200),
      proxyPanel.getByRole("combobox", { name: "当前片源代理", exact: true }).selectOption("default"),
    ]);
    await proxyPanel.getByRole("button", { name: "关闭面板", exact: true }).click();
    await page.getByRole("button", { name: "返回", exact: true }).click();

    const yamlC = [
      "mode: rule",
      "proxies:",
      `  - { name: ProxyC, type: http, server: 127.0.0.1, port: ${proxyC.port} }`,
      "proxy-groups:",
      `  - { name: Proxy, type: select, url: ${base}/, proxies: [ProxyC] }`,
      "rules:",
      "  - 'MATCH,Proxy'",
    ].join("\n");
    await page.evaluate(data => {
      window.__HPP_TEST_PROXY_NAME__ = "SecondProfile";
      window.__HPP_TEST_PROXY_YAML__ = data;
    }, yamlC);

    await openSettings(page);
    await openProxyDialog();
    await dialog.locator(".hg-proxy-profiles-add").getByRole("button", { name: "导入文件", exact: true }).click();
    const profileList = dialog.getByRole("radiogroup", { name: "内置代理配置列表", exact: true });
    await profileList.getByRole("radio", { name: /SecondProfile/ }).waitFor();
    assert.equal(await profileList.getByRole("radio").count(), 2);
    assert.equal(await profileList.getByRole("radio", { name: /SecondProfile/ }).getAttribute("aria-checked"), "true");

    await dialog.getByRole("button", { name: "重命名", exact: true }).click();
    await dialog.getByLabel("配置名称", { exact: true }).fill("备用线路配置");
    await dialog.getByRole("button", { name: "确定", exact: true }).click();
    await profileList.getByRole("radio", { name: /备用线路配置/ }).waitFor();

    await dialog.getByRole("button", { name: "保存", exact: true }).click();
    await dialog.waitFor({ state: "detached" });
    await page.evaluate(() => { delete window.__HPP_TEST_PROXY_NAME__; });

    const twoProfiles = await dispatch({ action: "proxy.get", params: {} });
    assert(twoProfiles.ok, JSON.stringify(twoProfiles));
    assert.equal(twoProfiles.value.profiles.length, 2);
    assert.equal(twoProfiles.value.profile?.name, "备用线路配置");
    const firstProfileId = twoProfiles.value.profiles.find(p => p.name !== "备用线路配置")?.id;
    assert(firstProfileId, "expected original profile id to remain");

    proxyA.reset();
    proxyB.reset();
    proxyC.reset();
    await page.getByRole("navigation", { name: "主导航" }).getByRole("button", { name: "搜索", exact: true }).click();
    const searchBoxF = page.getByRole("textbox", { name: "搜索所有插件" });
    await searchBoxF.fill("Concord");
    await searchBoxF.press("Enter");
    await page.getByRole("button", { name: /合成影像/ }).click();
    await page.getByRole("dialog", { name: "作品详情" }).getByRole("button", { name: "代理验证", exact: true }).click();
    await page.waitForFunction(() => (document.querySelector("video")?.currentTime ?? 0) > 0.2, null, { timeout: 12000 });
    assert(proxyC.state.hits > 0, `expected ProxyC traffic for 备用线路配置, got ${proxyC.state.hits}`);
    assert.equal(proxyA.state.hits, 0, `expected zero ProxyA traffic for 备用线路配置, got ${proxyA.state.hits}`);
    assert.equal(proxyB.state.hits, 0, `expected zero ProxyB traffic for 备用线路配置, got ${proxyB.state.hits}`);

    const proxyPanelF = await openPlayerProxyPanel(page);
    const profileSelect = proxyPanelF.getByLabel("代理配置", { exact: true });
    await profileSelect.waitFor();
    await Promise.all([
      page.waitForResponse(response => response.url().endsWith("/__hpp_test_ipc")
        && response.request().postDataJSON()?.action === "proxy.set"
        && response.status() === 200),
      profileSelect.selectOption(firstProfileId),
    ]);
    const switchedBack = await dispatch({ action: "proxy.get", params: {} });
    assert(switchedBack.ok, JSON.stringify(switchedBack));
    assert.equal(switchedBack.value.activeProfileId, firstProfileId);
    await proxyPanelF.getByRole("button", { name: "关闭面板", exact: true }).click();
    await page.getByRole("button", { name: "返回", exact: true }).click();

    await openSettings(page);
    await openProxyDialog();
    await profileList.getByRole("radio", { name: /备用线路配置/ }).click();
    await dialog.getByRole("button", { name: "移除配置", exact: true }).click();
    await dialog.getByRole("button", { name: "移除", exact: true }).click();
    await dialog.getByRole("button", { name: "保存", exact: true }).click();
    await dialog.waitFor({ state: "detached" });

    const afterDeleteOne = await dispatch({ action: "proxy.get", params: {} });
    assert(afterDeleteOne.ok, JSON.stringify(afterDeleteOne));
    assert.equal(afterDeleteOne.value.source, "builtin");
    assert.equal(afterDeleteOne.value.profiles.length, 1);
    assert.equal(afterDeleteOne.value.activeProfileId, firstProfileId);

    // Sub-flow G: multiNodeMedia persistence & multi-node striping across healthy ProxyA + ProxyB.
    const healthyYaml = [
      "mode: rule",
      "proxies:",
      `  - { name: ProxyA, type: http, server: 127.0.0.1, port: ${proxyA.port} }`,
      `  - { name: ProxyB, type: http, server: 127.0.0.1, port: ${proxyB.port} }`,
      "proxy-groups:",
      `  - { name: Proxy, type: select, url: ${base}/, proxies: [ProxyA, ProxyB] }`,
      "rules:",
      "  - 'MATCH,Proxy'",
    ].join("\n");
    await page.evaluate(data => { window.__HPP_TEST_PROXY_YAML__ = data; }, healthyYaml);

    await openProxyDialog();
    await dialog.getByRole("button", { name: "替换文件", exact: true }).click();
    await dialog.getByLabel("Proxy 节点", { exact: true }).selectOption("ProxyA");
    await dialog.locator("details.hg-proxy-advanced > summary").click();
    const multiToggle = dialog.getByRole("button", { name: "多节点并发分片", exact: true });
    if (await multiToggle.getAttribute("aria-pressed") !== "true") await multiToggle.click();
    assert.equal(await multiToggle.getAttribute("aria-pressed"), "true");
    await dialog.getByRole("button", { name: "保存", exact: true }).click();
    await dialog.waitFor({ state: "detached" });
    await page.reload();

    const multiPersisted = await dispatch({ action: "proxy.get", params: {} });
    assert(multiPersisted.ok, JSON.stringify(multiPersisted));
    assert.equal(multiPersisted.value.multiNodeMedia, true);

    proxyA.reset();
    proxyB.reset();
    await page.getByRole("navigation", { name: "主导航" }).getByRole("button", { name: "搜索", exact: true }).click();
    const searchBoxG = page.getByRole("textbox", { name: "搜索所有插件" });
    await searchBoxG.fill("Concord");
    await searchBoxG.press("Enter");
    await page.getByRole("button", { name: /合成影像/ }).click();
    await page.getByRole("dialog", { name: "作品详情" }).getByRole("button", { name: "加速大文件", exact: true }).click();
    await page.waitForFunction(() => (document.querySelector("video")?.currentTime ?? 0) > 0.2, null, { timeout: 15000 });
    await page.locator(".hg-player-ui:visible").hover();
    await page.locator(".player-accel-btn").filter({ hasText: "多节点" }).waitFor({ timeout: 10000 });
    const waitStart = Date.now();
    while ((proxyA.state.hits === 0 || proxyB.state.hits === 0) && Date.now() - waitStart < 10000) {
      await new Promise(resolve => setTimeout(resolve, 150));
    }
    assert(proxyA.state.hits > 0 && proxyB.state.hits > 0, `expected striping across ProxyA and ProxyB, got A=${proxyA.state.hits}, B=${proxyB.state.hits}`);
    await page.getByRole("button", { name: "返回", exact: true }).click();

    // Sub-flow H: Category page proxy settings modal (PluginProxyDialog).
    await selectCategorySource(page, "Concord 代理测试源");
    await page.getByRole("button", { name: "代理设置", exact: true }).click();
    const catDialog = page.getByRole("dialog", { name: "代理设置", exact: true });
    await catDialog.waitFor();
    await Promise.all([
      page.waitForResponse(response => response.url().endsWith("/__hpp_test_ipc")
        && response.request().postDataJSON()?.action === "proxy.plugin.set"
        && response.status() === 200),
      catDialog.getByRole("combobox", { name: "当前片源代理", exact: true }).selectOption("proxy"),
    ]);
    await catDialog.getByRole("button", { name: "测试节点", exact: true }).click();
    await catDialog.locator(".hg-proxy-node-item").filter({ hasText: "ProxyA" }).filter({ hasText: /\d+\s*ms/ }).waitFor({ timeout: 10000 });
    await catDialog.getByRole("button", { name: "关闭代理设置", exact: true }).click();
    await catDialog.waitFor({ state: "detached" });

    const pluginList = await dispatch({ action: "list", params: {} });
    assert(pluginList.ok, JSON.stringify(pluginList));
    const concordPlugin = pluginList.value.find(p => p.meta.id === "fixture.concord-e2e");
    assert.equal(concordPlugin?.proxyMode, "proxy");

    report.passed.push("Concord built-in proxy E2E: Base64/YAML import, node latency test, draft probe, real plugin+video traffic through ProxyA, live node switch to ProxyB, per-plugin direct bypass, multi-profile management & switching, multiNodeMedia striping across ProxyA+ProxyB, and category PluginProxyDialog");
  } finally {
    await dispatch({ action: "proxy.set", params: { source: "system", policy: "auto", removeProfile: true, multiNodeMedia: false } });
    await proxyA.close();
    await proxyB.close();
    await proxyC.close();
  }
}
