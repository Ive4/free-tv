import assert from "node:assert/strict";
import http from "node:http";
import net from "node:net";
import { openSettings, playerPanel } from "./frontend-navigation.mjs";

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
      export default hg => ({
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
                  { id: "ep1", index: 1, label: "节点验证 1" },
                  { id: "ep2", index: 2, label: "节点验证 2" },
                  { id: "ep3", index: 3, label: "直连验证 3" },
                ],
              }],
            };
          },
          resolvePlayback({ episodeId }) {
            return {
              streams: [{
                url: base + "/clip.mp4?ep=" + episodeId,
                format: "progressive",
                label: "MP4",
              }],
            };
          },
        },
      });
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
    await page.getByRole("dialog", { name: "作品详情" }).getByRole("button", { name: "节点验证 1", exact: true }).click();
    await page.waitForFunction(() => (document.querySelector("video")?.currentTime ?? 0) > 0.2, null, { timeout: 12000 });
    assert(proxyA.state.hits > 0, `expected ProxyA traffic for ep1, got ${proxyA.state.hits}`);
    assert.equal(proxyB.state.hits, 0, `expected zero ProxyB traffic for ep1, got ${proxyB.state.hits}`);
    assert(upstream.some(req => req.url === "/clip.mp4?ep=ep1"), "expected upstream request for ep1");

    // Sub-flow D: Live node switch (ProxyA -> ProxyB) in Player Proxy Panel + fresh episode playback.
    const proxyPanel = await openPlayerProxyPanel(page);
    await Promise.all([
      page.waitForResponse(response => response.url().endsWith("/__hpp_test_ipc")
        && response.request().postDataJSON()?.action === "proxy.set"
        && response.status() === 200),
      proxyPanel.getByLabel("Proxy 节点", { exact: true }).selectOption("ProxyB"),
    ]);
    await proxyPanel.getByRole("button", { name: "关闭面板", exact: true }).click();

    proxyA.reset();
    proxyB.reset();
    let prevSrc = await page.locator("video").getAttribute("src");
    await playerPanel(page, "选集");
    await page.getByRole("button", { name: "节点验证 2", exact: true }).click();
    const closeEpisodesAfterD = page.getByRole("complementary", { name: "选集", exact: true }).getByRole("button", { name: "关闭面板", exact: true });
    if (await closeEpisodesAfterD.isVisible()) await closeEpisodesAfterD.click();
    await page.waitForFunction(previous => {
      const video = document.querySelector("video");
      return video?.getAttribute("src") !== previous && video.currentTime > 0.2;
    }, prevSrc, { timeout: 12000 });
    assert(proxyB.state.hits > 0, `expected ProxyB traffic for ep2, got ${proxyB.state.hits}`);
    assert.equal(proxyA.state.hits, 0, `expected zero ProxyA traffic for ep2, got ${proxyA.state.hits}`);
    assert(upstream.some(req => req.url === "/clip.mp4?ep=ep2"), "expected upstream request for ep2");

    // Sub-flow E: Per-plugin "direct" override bypasses Concord.
    const proxyPanelDirect = await openPlayerProxyPanel(page);
    await Promise.all([
      page.waitForResponse(response => response.url().endsWith("/__hpp_test_ipc")
        && response.request().postDataJSON()?.action === "proxy.plugin.set"
        && response.status() === 200),
      proxyPanelDirect.getByRole("combobox", { name: "当前片源代理", exact: true }).selectOption("direct"),
    ]);
    await proxyPanelDirect.getByRole("button", { name: "关闭面板", exact: true }).click();

    const beforeA = proxyA.state.hits;
    const beforeB = proxyB.state.hits;
    prevSrc = await page.locator("video").getAttribute("src");
    await playerPanel(page, "选集");
    await page.getByRole("button", { name: "直连验证 3", exact: true }).click();
    const closeEpisodesAfterE = page.getByRole("complementary", { name: "选集", exact: true }).getByRole("button", { name: "关闭面板", exact: true });
    if (await closeEpisodesAfterE.isVisible()) await closeEpisodesAfterE.click();
    await page.waitForFunction(previous => {
      const video = document.querySelector("video");
      return video?.getAttribute("src") !== previous && video.currentTime > 0.2;
    }, prevSrc, { timeout: 12000 });
    assert.equal(proxyA.state.hits, beforeA, `expected ProxyA untouched on direct override (${beforeA} -> ${proxyA.state.hits})`);
    assert.equal(proxyB.state.hits, beforeB, `expected ProxyB untouched on direct override (${beforeB} -> ${proxyB.state.hits})`);
    assert(upstream.some(req => req.url === "/clip.mp4?ep=ep3"), "expected upstream request for ep3");

    report.passed.push("Concord built-in proxy E2E: Base64/YAML import, node latency test, draft probe, real plugin+video traffic through ProxyA, live node switch to ProxyB, and per-plugin direct bypass");
  } finally {
    await dispatch({ action: "proxy.set", params: { source: "system", policy: "auto", removeProfile: true } });
    await proxyA.close();
    await proxyB.close();
  }
}
