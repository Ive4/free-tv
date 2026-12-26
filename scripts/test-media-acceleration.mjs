import assert from "node:assert/strict";
import http from "node:http";
import net from "node:net";
import { playerPanel } from "./frontend-navigation.mjs";

function startConnectProxy() {
  const sockets = new Set();
  const state = { hits: 0, bytes: 0 };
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
      upstreamSocket.on("data", chunk => { state.bytes += chunk.length; });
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
          state.bytes = 0;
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

async function waitForAccelBadge(page, text, timeout = 10000, diag = null) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const player = page.locator(".hg-player-ui:visible");
    if (await player.count()) await player.hover().catch(() => {});
    const btn = page.locator(".player-accel-btn");
    const content = await btn.textContent().catch(() => "");
    if (content?.includes(text)) return;
    await new Promise(resolve => setTimeout(resolve, 200));
  }
  const actual = await page.locator(".player-accel-btn").textContent().catch(() => "<missing>");
  let extra = "";
  if (diag) {
    try {
      const btn = page.locator(".player-accel-btn");
      await btn.click({ timeout: 2000 }).catch(() => {});
      const popover = page.getByRole("dialog", { name: "多连接加速", exact: true });
      const mode = await popover.locator(".player-accel-mode").textContent().catch(() => null);
      const note = await popover.locator(".player-accel-note").textContent().catch(() => null);
      const chip = await popover.locator(".player-accel-chip").textContent().catch(() => null);
      const status = await diag.dispatch({ action: "media.acceleration.status", params: {} }).catch(() => null);
      const lastMedia = diag.mediaLog?.at(-1);
      const sessionStatus = lastMedia?.sid
        ? await diag.dispatch({ action: "media.acceleration.status", params: { sessionId: lastMedia.sid, version: 0 } }).catch(() => null)
        : null;
      const reqs = diag.upstream.filter(r => r.url.includes("accel-clip") || r.url.includes("hls-br") || r.url.includes("dash-accel"));
      extra = `\n  diag: mode=${JSON.stringify(mode)} note=${JSON.stringify(note)} chip=${JSON.stringify(chip)} global=${JSON.stringify(status?.value)} session=${JSON.stringify(sessionStatus?.value)} mediaLog=${JSON.stringify(diag.mediaLog)} reqs=${JSON.stringify(reqs.slice(-10))}`;
    } catch {}
  }
  throw new Error(`Expected .player-accel-btn to include "${text}", got "${actual}"${extra}`);
}

async function openAccelPopover(page) {
  const player = page.locator(".hg-player-ui:visible");
  await player.hover();
  const btn = player.locator(".player-accel-btn");
  await btn.waitFor({ state: "attached" });
  await btn.click();
  const popover = page.getByRole("dialog", { name: "多连接加速", exact: true });
  await popover.waitFor();
  return popover;
}

async function chooseEpisodeOnly(page, name) {
  await playerPanel(page, "选集");
  await page.getByRole("button", { name, exact: true }).click();
  const closePanel = page.getByRole("complementary", { name: "选集", exact: true }).getByRole("button", { name: "关闭面板", exact: true });
  if (await closePanel.isVisible().catch(() => false)) await closePanel.click();
}

export async function testMediaAcceleration({ page, dispatch, base, upstream, report }) {
  const mediaLog = [];
  page.on("response", res => {
    const u = res.url();
    const m = u.match(/\/hpp\/([^/]+)\/(\d+)/);
    if (m) {
      const reqH = res.request().headers();
      const resH = res.headers();
      mediaLog.push({
        sid: m[1],
        idx: m[2],
        status: res.status(),
        reqRange: reqH.range,
        reqCacheControl: reqH["cache-control"],
        reqIfRange: reqH["if-range"],
        resContentRange: resH["content-range"],
        resContentLength: resH["content-length"],
        resContentType: resH["content-type"],
      });
    }
  });
  const diag = { dispatch, upstream, mediaLog };
  const fixturePlugin = `
    export const meta = {
      id: "fixture.accel-e2e",
      name: "多连接加速测试源",
      version: "1.0.0",
      protocol: 1,
      allowInsecureHttp: true,
      defaultHeaders: { "X-Fixture-Token": "local-fixture" },
    };
    const base = ${JSON.stringify(base)};
    export default () => {
      let count = 0;
      return {
        search: {
          search() {
            return { items: [{ id: "accel-item", title: "加速测试影片", type: "short" }], next: null };
          },
        },
        media: {
          getDetail({ id }) {
            return {
              id,
              title: "加速测试影片",
              playlists: [{
                id: "main",
                episodes: [
                  { id: "ep-prog", index: 1, label: "渐进大文件" },
                  { id: "ep-hls-br", index: 2, label: "HLS ByteRange" },
                  { id: "ep-dash", index: 3, label: "DASH 分片" },
                ],
              }],
            };
          },
          resolvePlayback({ episodeId }) {
            const n = ++count;
            if (episodeId === "ep-hls-br") {
              return { streams: [{ url: base + "/hls-br/list.m3u8?r=" + n, format: "hls", label: "HLS BR" }] };
            }
            if (episodeId === "ep-dash") {
              return { streams: [{ url: base + "/dash-accel/fixture.mpd?r=" + n, format: "dash", label: "DASH" }] };
            }
            return { streams: [{ url: base + "/accel-clip.mp4?r=" + n, format: "progressive", label: "MP4 5MB" }] };
          },
        },
      };
    };
  `;

  const imported = await dispatch({ action: "import", params: { code: fixturePlugin } });
  assert.equal(imported.value?.status, "ready", JSON.stringify(imported));

  let proxyA = null;
  let proxyB = null;
  try {
    // Flow 1: Progressive MP4 (>= 4 MiB) concurrent acceleration.
    await page.reload();
    await page.getByRole("navigation", { name: "主导航" }).getByRole("button", { name: "搜索", exact: true }).click();
    const searchBox = page.getByRole("textbox", { name: "搜索所有插件" });
    await searchBox.fill("加速");
    await searchBox.press("Enter");
    await page.getByRole("button", { name: /加速测试影片/ }).click();
    await page.getByRole("dialog", { name: "作品详情" }).getByRole("button", { name: "渐进大文件", exact: true }).click();
    await page.waitForFunction(() => (document.querySelector("video")?.currentTime ?? 0) > 0.2, null, { timeout: 15000 });
    await waitForAccelBadge(page, "多连", 10000, diag);

    const popover = await openAccelPopover(page);
    await popover.locator(".player-accel-mode").filter({ hasText: "渐进并发" }).waitFor({ timeout: 10000 });
    const accelToggle = popover.getByRole("button", { name: "多连接加速", exact: true });
    assert.equal(await accelToggle.getAttribute("aria-pressed"), "true");
    const multiToggle = popover.getByRole("button", { name: "多节点并发分片", exact: true });
    assert.equal(await multiToggle.isDisabled(), true);
    await popover.locator(".player-accel-chip").filter({ hasText: "需内置代理" }).waitFor();

    await popover.getByRole("button", { name: "前往代理设置", exact: true }).click();
    await popover.waitFor({ state: "detached" });
    const proxyPanel = page.getByRole("complementary", { name: "代理设置", exact: true });
    await proxyPanel.waitFor();
    await proxyPanel.getByRole("button", { name: "关闭面板", exact: true }).click();

    // Flow 2: Global acceleration toggle OFF, single-connection fallback & persistence.
    const popoverOff = await openAccelPopover(page);
    await Promise.all([
      page.waitForResponse(response => response.url().endsWith("/__hpp_test_ipc")
        && response.request().postDataJSON()?.action === "media.acceleration.set"
        && response.status() === 200),
      popoverOff.getByRole("button", { name: "多连接加速", exact: true }).click(),
    ]);
    await waitForAccelBadge(page, "已关");
    await popoverOff.locator(".player-accel-mode").filter({ hasText: "单连接" }).waitFor();
    await popoverOff.locator(".player-accel-note").filter({ hasText: "已关闭多连接加速" }).waitFor();

    const statusOff = await dispatch({ action: "media.acceleration.status", params: {} });
    assert(statusOff.ok, JSON.stringify(statusOff));
    assert.equal(statusOff.value.enabled, false);

    await page.reload();
    const persistedOff = await dispatch({ action: "media.acceleration.status", params: {} });
    assert(persistedOff.ok, JSON.stringify(persistedOff));
    assert.equal(persistedOff.value.enabled, false);

    await page.getByRole("navigation", { name: "主导航" }).getByRole("button", { name: "搜索", exact: true }).click();
    const searchBox2 = page.getByRole("textbox", { name: "搜索所有插件" });
    await searchBox2.fill("加速");
    await searchBox2.press("Enter");
    await page.getByRole("button", { name: /加速测试影片/ }).click();
    await page.getByRole("dialog", { name: "作品详情" }).getByRole("button", { name: "渐进大文件", exact: true }).click();
    await page.waitForFunction(() => (document.querySelector("video")?.currentTime ?? 0) > 0.2, null, { timeout: 15000 });
    await waitForAccelBadge(page, "已关");

    const popoverOn = await openAccelPopover(page);
    await Promise.all([
      page.waitForResponse(response => response.url().endsWith("/__hpp_test_ipc")
        && response.request().postDataJSON()?.action === "media.acceleration.set"
        && response.status() === 200),
      popoverOn.getByRole("button", { name: "多连接加速", exact: true }).click(),
    ]);
    const statusOn = await dispatch({ action: "media.acceleration.status", params: {} });
    assert(statusOn.ok, JSON.stringify(statusOn));
    assert.equal(statusOn.value.enabled, true);
    await page.keyboard.press("Escape");
    await popoverOn.waitFor({ state: "detached" });

    // Flow 3: HLS ByteRange VOD acceleration.
    await chooseEpisodeOnly(page, "HLS ByteRange");
    await page.waitForFunction(() => (document.querySelector("video")?.currentTime ?? 0) > 0.2, null, { timeout: 15000 });
    const popoverHls = await openAccelPopover(page);
    await popoverHls.locator(".player-accel-mode").filter({ hasText: "ByteRange 预取" }).waitFor({ timeout: 10000 });
    await waitForAccelBadge(page, "多连");
    await page.keyboard.press("Escape");
    await popoverHls.waitFor({ state: "detached" });

    // Flow 4: Static DASH VOD acceleration.
    await chooseEpisodeOnly(page, "DASH 分片");
    await page.waitForFunction(() => (document.querySelector("video")?.currentTime ?? 0) > 0.2, null, { timeout: 15000 });
    const popoverDash = await openAccelPopover(page);
    await popoverDash.locator(".player-accel-mode").filter({ hasText: "DASH 加速" }).waitFor({ timeout: 10000 });
    await waitForAccelBadge(page, "多连");
    await page.keyboard.press("Escape");
    await popoverDash.waitFor({ state: "detached" });

    // Flow 5: Multi-node toggle directly from acceleration popover when builtin-proxy is available.
    const proxyInitial = await dispatch({ action: "proxy.get", params: {} });
    assert(proxyInitial.ok, JSON.stringify(proxyInitial));
    if (proxyInitial.value.builtinAvailable) {
      proxyA = await startConnectProxy();
      proxyB = await startConnectProxy();
      const yaml = [
        "mode: rule",
        "proxies:",
        `  - { name: ProxyA, type: http, server: 127.0.0.1, port: ${proxyA.port} }`,
        `  - { name: ProxyB, type: http, server: 127.0.0.1, port: ${proxyB.port} }`,
        "proxy-groups:",
        `  - { name: Proxy, type: select, url: ${base}/, proxies: [ProxyA, ProxyB] }`,
        "rules:",
        "  - 'MATCH,Proxy'",
      ].join("\n");
      const prepared = await dispatch({ action: "proxy.prepare", params: { input: { kind: "yaml", name: "AccelMulti", yaml } } });
      assert(prepared.ok, JSON.stringify(prepared));
      const setRes = await dispatch({
        action: "proxy.set",
        params: {
          source: "builtin",
          policy: "proxy",
          multiNodeMedia: false,
          activeProfileId: prepared.value.draftId,
          profiles: [{ id: prepared.value.draftId, draftId: prepared.value.draftId, name: "AccelMulti", nodes: { Proxy: "ProxyA" } }],
        },
      });
      assert(setRes.ok, JSON.stringify(setRes));
      await page.evaluate(() => window.dispatchEvent(new Event("hpp.proxy.changed")));

      await chooseEpisodeOnly(page, "渐进大文件");
      await page.waitForFunction(() => (document.querySelector("video")?.currentTime ?? 0) > 0.2, null, { timeout: 15000 });

      const popoverMulti = await openAccelPopover(page);
      const multiBtn = popoverMulti.getByRole("button", { name: "多节点并发分片", exact: true });
      await popoverMulti.locator(".player-accel-chip").filter({ hasText: "已关闭" }).waitFor({ timeout: 10000 });
      assert.equal(await multiBtn.isDisabled(), false);

      await Promise.all([
        page.waitForResponse(response => response.url().endsWith("/__hpp_test_ipc")
          && response.request().postDataJSON()?.action === "proxy.set"
          && response.status() === 200),
        multiBtn.click(),
      ]);
      const afterMultiOn = await dispatch({ action: "proxy.get", params: {} });
      assert(afterMultiOn.ok, JSON.stringify(afterMultiOn));
      assert.equal(afterMultiOn.value.multiNodeMedia, true);

      proxyA.reset();
      proxyB.reset();
      const prevSrc = await page.locator("video").getAttribute("src");
      await page.keyboard.press("Escape");
      await popoverMulti.waitFor({ state: "detached" });
      await playerPanel(page, "播放设置");
      await page.getByRole("button", { name: "刷新", exact: true }).click();
      await page.waitForFunction(previous => {
        const video = document.querySelector("video");
        return video?.getAttribute("src") !== previous && video.currentTime > 0.2;
      }, prevSrc, { timeout: 15000 });

      await waitForAccelBadge(page, "多节点");
      const popoverActiveMulti = await openAccelPopover(page);
      await popoverActiveMulti.locator(".player-accel-chip").filter({ hasText: "2 节点" }).waitFor({ timeout: 10000 });
      const waitStart = Date.now();
      while ((proxyA.state.bytes === 0 || proxyB.state.bytes === 0) && Date.now() - waitStart < 10000) {
        await new Promise(resolve => setTimeout(resolve, 150));
      }
      assert(proxyA.state.bytes > 0 && proxyB.state.bytes > 0, `expected multi-node striping on ProxyA and ProxyB, got A=${proxyA.state.bytes}B (${proxyA.state.hits} connects), B=${proxyB.state.bytes}B (${proxyB.state.hits} connects)`);
      report.passed.push("Media acceleration E2E: progressive 5 MiB concurrent mode, global toggle off/on persistence, HLS ByteRange prefetch, static DASH acceleration, and direct multi-node toggle & striping");
    } else {
      report.passed.push("Media acceleration E2E: progressive 5 MiB concurrent mode, global toggle off/on persistence, HLS ByteRange prefetch, and static DASH acceleration (builtin-proxy disabled in dev_host)");
    }
  } finally {
    await dispatch({ action: "media.acceleration.set", params: { enabled: true } });
    await dispatch({ action: "proxy.set", params: { source: "system", policy: "auto", removeProfile: true, multiNodeMedia: false } });
    await proxyA?.close();
    await proxyB?.close();
  }
}
