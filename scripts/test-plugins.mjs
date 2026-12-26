import { createHash } from "node:crypto";
import { testPhonePlaybackHandoff, testTvPlaybackHandoff } from "./test-playback-handoff.mjs";
import { openSettings, openPluginCenter, selectCategorySource, installedTab, importTab, pasteSource, playerPanel, chooseEpisode } from "./frontend-navigation.mjs";
// Windows integration: real Rust/QuickJS + real React + Edge media decoding.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createServer } from "node:http";
import { existsSync } from "node:fs";
import { mkdir, mkdtemp, readFile, writeFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { createInterface } from "node:readline";
import { chromium } from "playwright-core";
import { createServer as createViteServer } from "vite";
import { testPluginSocial } from "./test-plugin-social.mjs";
import { testPluginExtraContent } from "./test-plugin-extra-content.mjs";
import { testPluginFeed } from "./test-plugin-feed.mjs";
import { testPluginSourceSwitch } from "./test-plugin-source-switch.mjs";
import { testPluginBrowsing } from "./test-plugin-browsing.mjs";
import { testTypeCategory } from "./test-type-category.mjs";
import { testPluginAggregateSearch } from "./test-plugin-aggregate-search.mjs";
import { testResolverPreferences } from "./test-plugin-resolver-preferences.mjs";
import { testWatchExperience } from "./test-watch-experience.mjs";
import { testFrontend } from "./test-frontend.mjs";
import { testPreferences } from "./test-preferences.mjs";
import { testBuiltinProxy } from "./test-builtin-proxy.mjs";
import { testMediaAcceleration } from "./test-media-acceleration.mjs";
import { testPluginUpdates } from "./test-plugin-updates.mjs";
import { testSourceManagement } from "./test-source-management.mjs";
import { testPluginCollection } from "./test-plugin-collection.mjs";
import { testPluginSync } from "./test-plugin-sync.mjs";
import { testLibrarySync } from "./test-library-sync.mjs";
import { testAndroidTv, testDesktopRemoteNavigation, testPhoneRemote } from "./test-android-tv.mjs";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const output = join(root, "test-results", "plugins", new Date().toISOString().replace(/[:.]/g, "-"));
await mkdir(output, { recursive: true });
const data = await mkdtemp(join(tmpdir(), "hghub-hpp-"));
const report = { platform: process.platform, transport: "Windows Rust QuickJS host; Chromium browser; stdio replaces Tauri IPC only", passed: [], external: [] };
let host, browser, page, vite, server;
try {
  // The host checks the cache migration marker before creating plugin state.
  await mkdir(join(data, ".cache"));
  const pending = new Map(); let serial = 0;
  let readyResolve, readyReject;
  const ready = new Promise((resolve, reject) => { readyResolve = resolve; readyReject = reject; });
  host = spawn(join(process.env.CARGO_TARGET_DIR || join(root, "src-tauri/crates/hpp/target"), "debug/examples", process.platform === "win32" ? "dev_host.exe" : "dev_host"), [data, "--relaxed"], { cwd: root, windowsHide: true, stdio: ["pipe", "pipe", "pipe"] });
  host.on("error", readyReject); host.stderr.on("data", chunk => process.stderr.write(chunk));
  createInterface({ input: host.stdout }).on("line", line => {
    const message = JSON.parse(line);
    if (message.ready) readyResolve(); else { const entry = pending.get(message.id); if (entry) { pending.delete(message.id); entry.resolve(message); } }
  });
  host.on("exit", code => { for (const p of pending.values()) p.reject(new Error(`Host exited: ${code}`)); pending.clear(); });
  await ready;
  const dispatch = args => new Promise((resolve, reject) => { const id = ++serial; pending.set(id, { resolve, reject }); host.stdin.write(JSON.stringify({ id, ...args }) + "\n"); });
  browser = await chromium.launch({ headless: true, executablePath: resolveBrowserExecutable(), args: ["--autoplay-policy=no-user-gesture-required", "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1, EXCLUDE localhost"] });
  page = await browser.newPage({ viewport: { width: 1180, height: 820 } });
  // Generate original H.264 media locally; no downloaded content or FFmpeg needed.
  await page.goto("about:blank");
  const clipDuration = process.argv.some(arg => ["--ass-subtitles", "--external-audio"].includes(arg)) ? 11000 : 6000;
  const audioFixture = process.argv.some(arg => ["--external-audio", "--downloads"].includes(arg)) ? toneWav(12) : null;
  const recording = await page.evaluate(async duration => {
    const mime = ["video/mp4;codecs=avc1.42001E", "video/mp4;codecs=avc1.42E01E", "video/mp4"].find(x => MediaRecorder.isTypeSupported(x));
    if (!mime) throw new Error("Browser cannot record an H.264 MP4 fixture");
    const canvas = document.createElement("canvas"); canvas.width = 320; canvas.height = 180;
    const context = canvas.getContext("2d"), stream = canvas.captureStream(20), recorder = new MediaRecorder(stream, { mimeType: mime, videoBitsPerSecond: 200000 });
    const chunks = [], finished = new Promise(resolve => { recorder.onstop = resolve; }); recorder.ondataavailable = event => chunks.push(event.data);
    recorder.start(); const started = performance.now();
    await new Promise(resolve => { const draw = () => { const elapsed = performance.now() - started; context.fillStyle = "#19334a"; context.fillRect(0, 0, 320, 180); context.fillStyle = "#60cdff"; context.fillRect((elapsed / 15) % 280, 120, 40, 20); context.font = "24px sans-serif"; context.fillText("FreeTV / local fixture", 24, 75); if (elapsed < duration) requestAnimationFrame(draw); else resolve(); }; draw(); });
    recorder.stop(); await finished; stream.getTracks().forEach(t => t.stop());
    const bytes = new Uint8Array(await new Blob(chunks).arrayBuffer()); let binary = ""; for (const byte of bytes) binary += String.fromCharCode(byte); return btoa(binary);
  }, clipDuration);
  const clip = Buffer.from(recording, "base64"); await writeFile(join(output, "clip.mp4"), clip);
  const padSize = 2621440;
  const freeBox = Buffer.alloc(padSize);
  freeBox.writeUInt32BE(padSize, 0);
  freeBox.write("free", 4, "ascii");
  const downloadClip = Buffer.concat([clip, freeBox]);
  const needAccelClip = process.argv.some(arg => ["--media-acceleration", "--builtin-proxy"].includes(arg));
  let accelClip = null;
  if (needAccelClip) {
    const accelPadSize = Math.max(8, 5 * 1024 * 1024 - clip.length);
    const accelFreeBox = Buffer.alloc(accelPadSize);
    accelFreeBox.writeUInt32BE(accelPadSize, 0);
    accelFreeBox.write("free", 4, "ascii");
    accelClip = Buffer.concat([clip, accelFreeBox]);
  }
  const boxes = []; for (let offset = 0; offset + 8 <= clip.length;) { const size = clip.readUInt32BE(offset); assert(size >= 8 && offset + size <= clip.length, "Expected bounded MP4 boxes"); boxes.push({ offset, size, type: clip.toString("ascii", offset + 4, offset + 8) }); offset += size; }
  const firstFragment = boxes.find(b => b.type === "moof"); assert(firstFragment, "Expected fragmented MP4");
  const initialization = clip.subarray(0, firstFragment.offset), fragment = clip.subarray(firstFragment.offset);
  const needMediaAccelFixtures = process.argv.includes("--media-acceleration");
  const hlsByteRangeBlob = needMediaAccelFixtures ? Buffer.concat([initialization, fragment, fragment]) : null;
  const upstream = [], distributionRequests = [];
  const distributionFiles = new Map();
  const delayedDownloads = new Map();
  let unblockDownload, downloadOffline = false;
  const downloadDelay = new Promise(resolve => { unblockDownload = resolve; });
  server = createServer(async (req, res) => {
    const url = new URL(req.url, "http://localhost");
    if (url.pathname.startsWith("/distribution/")) {
      distributionRequests.push({ path: url.pathname, headers: req.headers });
      if (url.pathname === "/distribution/start") { res.writeHead(302, { Location: "/distribution/set/list" }); return res.end(); }
      const content = distributionFiles.get(url.pathname);
      res.writeHead(content === undefined ? 404 : 200, { "Content-Type": "application/octet-stream" });
      const delay = delayedDownloads.get(url.pathname);
      if (delay) return void delay.then(() => res.end(content));
      return res.end(content);
    }
    const m3uFixture = process.argv.some(arg => ["--m3u-import", "--open-media", "--downloads"].includes(arg))
      && (url.pathname === "/m3u-clip.mp4" || url.pathname.startsWith("/m3u-hls/"));
    const dashFixture = process.argv.some(arg => ["--open-media", "--downloads"].includes(arg)) && url.pathname.startsWith("/dash/");
    const torrentFixture = process.argv.some(arg => ["--torrent-playback", "--playback-handoff-tv"].includes(arg))
      && url.pathname.startsWith("/torrent-video/");
    upstream.push({ url: url.pathname + url.search, range: req.headers.range, token: req.headers["x-fixture-token"], publicFixture: m3uFixture || torrentFixture || dashFixture });
    if (url.pathname === "/") { res.writeHead(200); return res.end("fixture root"); }
    if (!m3uFixture && !torrentFixture && !dashFixture && req.headers["x-fixture-token"] !== "local-fixture") { res.writeHead(403); return res.end("missing provider header"); }
    if (downloadOffline && (m3uFixture || dashFixture || url.searchParams.has("offline-track"))) {
      res.writeHead(503);
      return res.end();
    }
    const mediaPath = m3uFixture ? url.pathname.replace(/^\/m3u-/, "/") : url.pathname;
    let body, type;
    if (url.pathname === "/search") { type = "application/json"; body = Buffer.from(JSON.stringify({ items: [{ id: "one", title: "合成影像 · FreeTV", type: "short", cover: `${base}/cover.svg`, episodeCount: 3 }], next: null })); }
    else if (url.pathname === "/cover.svg") { type = "image/svg+xml"; body = Buffer.from('<svg xmlns="http://www.w3.org/2000/svg" width="320" height="480"><rect width="320" height="480" fill="#173b50"/><circle cx="220" cy="160" r="120" fill="#245e78"/><text x="35" y="340" fill="#b9e8ff" font-size="42">FreeTV</text><text x="35" y="380" fill="#7babbf" font-size="17">LOCAL FIXTURE</text></svg>'); }
    else if (url.pathname === "/invalid-cover.jpg") { type = "application/octet-stream"; body = Buffer.from("not an image"); }
    else if (mediaPath === "/clip.mp4" || torrentFixture) { body = clip; type = "video/mp4"; }
    else if (accelClip && url.pathname === "/accel-clip.mp4") { body = accelClip; type = "video/mp4"; }
    else if (hlsByteRangeBlob && url.pathname === "/hls-br/combined.mp4") { body = hlsByteRangeBlob; type = "video/mp4"; }
    else if (hlsByteRangeBlob && url.pathname === "/hls-br/list.m3u8") {
      type = "application/vnd.apple.mpegurl";
      body = Buffer.from(
        `#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:7\n#EXT-X-MEDIA-SEQUENCE:0\n` +
        `#EXT-X-MAP:URI="combined.mp4",BYTERANGE="${initialization.length}@0"\n` +
        `#EXTINF:6.1,\n#EXT-X-BYTERANGE:${fragment.length}@${initialization.length}\ncombined.mp4\n` +
        `#EXTINF:6.1,\n#EXT-X-BYTERANGE:${fragment.length}@${initialization.length + fragment.length}\ncombined.mp4\n` +
        `#EXT-X-ENDLIST\n`,
      );
    }
    else if (needMediaAccelFixtures && url.pathname === "/dash-accel/fixture.mpd") {
      type = "application/dash+xml";
      body = Buffer.from(`<?xml version="1.0" encoding="UTF-8"?>
        <MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT12S" minBufferTime="PT0.5S" profiles="urn:mpeg:dash:profile:isoff-on-demand:2011">
          <Period id="main"><AdaptationSet id="video" contentType="video" segmentAlignment="true">
            <Representation id="fixture" mimeType="video/mp4" codecs="avc1.42001E" bandwidth="200000" width="320" height="180">
              <SegmentList timescale="1000" duration="6000"><Initialization sourceURL="init.mp4"/><SegmentURL media="seg1.m4s"/><SegmentURL media="seg2.m4s"/></SegmentList>
            </Representation>
          </AdaptationSet></Period>
        </MPD>`);
    }
    else if (needMediaAccelFixtures && url.pathname === "/dash-accel/init.mp4") { body = initialization; type = "video/mp4"; }
    else if (needMediaAccelFixtures && (url.pathname === "/dash-accel/seg1.m4s" || url.pathname === "/dash-accel/seg2.m4s")) { body = fragment; type = "video/mp4"; }
    else if (url.pathname === "/download-clip.mp4") {
      if (downloadOffline) { res.writeHead(503); return res.end(); }
      const rangeMatch = /^bytes=(\d+)-/.exec(req.headers.range || "");
      if (req.headers.range === "bytes=0-262143" || (rangeMatch && Number(rangeMatch[1]) >= 2 * 1024 * 1024)) await downloadDelay;
      if (res.destroyed) return;
      body = downloadClip;
      type = "video/mp4";
      res.setHeader("ETag", '"download-fixture"');
    }
    else if (audioFixture && url.pathname === "/external-audio.wav") {
      if (req.headers["x-audio-fixture"] !== "audio-owner") {
        res.writeHead(403);
        return res.end("missing audio header");
      }
      body = audioFixture;
      type = "audio/wav";
    }
    else if (url.pathname === "/style.ass") {
      type = "text/x-ssa";
      body = Buffer.from(String.raw`[Script Info]
ScriptType: v4.00+
PlayResX: 320
PlayResY: 180
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,Liberation Sans,32,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,1,0,2,10,10,10,1
[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:00.70,0:00:03.30,Default,,0,0,0,,{\pos(72,50)\c&H0000FF&}第一句
Dialogue: 0,0:00:07.50,0:00:09.90,Default,,0,0,0,,{\pos(220,138)\c&H00FF00&}第二句
`);
    }
    else if (url.pathname === "/test-en.vtt" || url.pathname === "/test-zh.vtt") { body = Buffer.from("WEBVTT\n\n00:00.000 --> 00:06.000\nFixture subtitle\n"); type = "text/vtt"; }
    else if (dashFixture && url.pathname === "/dash/fixture.mpd") {
      type = "application/dash+xml";
      body = Buffer.from(`<?xml version="1.0" encoding="UTF-8"?>
        <MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT6S" minBufferTime="PT0.5S" profiles="urn:mpeg:dash:profile:isoff-on-demand:2011">
          <Period id="main"><AdaptationSet id="video" contentType="video" segmentAlignment="true">
            <Representation id="fixture" mimeType="video/mp4" codecs="avc1.42001E" bandwidth="200000" width="320" height="180">
              <SegmentList timescale="1000" duration="6000"><Initialization sourceURL="init.mp4"/><SegmentURL media="segment.m4s"/></SegmentList>
            </Representation>
          </AdaptationSet></Period>
        </MPD>`);
    }
    else if (mediaPath === "/hls/init.mp4" || url.pathname === "/dash/init.mp4") { body = initialization; type = "video/mp4"; }
    else if (mediaPath === "/hls/segment.m4s" || url.pathname === "/dash/segment.m4s") { body = fragment; type = "video/mp4"; }
    else if (mediaPath === "/hls/list.m3u8") { type = "application/vnd.apple.mpegurl"; body = Buffer.from('#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:7\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-MAP:URI="init.mp4"\n#EXTINF:6.1,\nsegment.m4s\n#EXT-X-ENDLIST\n'); }
    else { res.writeHead(404); return res.end(); }
    let status = 200, headers = { "Content-Type": type, "Accept-Ranges": "bytes" };
    const range = req.headers.range?.match(/^bytes=(\d+)-(\d*)$/);
    if (range) { const start = Number(range[1]), end = range[2] ? Math.min(Number(range[2]), body.length - 1) : body.length - 1; if (start >= body.length || end < start) { res.writeHead(416, { "Content-Range": `bytes */${body.length}` }); return res.end(); } status = 206; headers["Content-Range"] = `bytes ${start}-${end}/${body.length}`; body = body.subarray(start, end + 1); }
    headers["Content-Length"] = body.length; res.writeHead(status, headers); res.end(req.method === "HEAD" ? undefined : body);
  });
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve)); const base = `http://127.0.0.1:${server.address().port}`;
  vite = await createViteServer({
    root,
    server: { host: "127.0.0.1", port: 0, strictPort: false, watch: null },
    plugins: [{
      name: "hpp-test-ipc",
      configureServer(viteServer) {
        viteServer.middlewares.use("/__hpp_test_ipc", (req, res) => {
          const chunks = [];
          req.on("data", chunk => chunks.push(chunk));
          req.on("end", async () => {
            try {
              const response = await dispatch(JSON.parse(Buffer.concat(chunks).toString("utf8")));
              res.writeHead(200, { "Content-Type": "application/json" });
              res.end(JSON.stringify(response));
            } catch (err) {
              res.writeHead(500, { "Content-Type": "application/json" });
              res.end(JSON.stringify({ ok: false, error: { code: "INTERNAL", message: String(err) } }));
            }
          });
        });
      },
    }],
  }); await vite.listen(); const ui = vite.resolvedUrls.local[0];
  const errors = [];
  const connectPage = async page => {
    page.on("pageerror", e => errors.push(e.message));
    page.on("request", req => {
      const url = req.url();
      if (/^https?:\/\//.test(url) && new URL(url).hostname !== "127.0.0.1") {
        report.external.push(url);
      }
    });
  };
  await connectPage(page);
  if (!process.argv.includes("--frontend") && !process.argv.includes("--experience")) await page.addInitScript(() => { if (!localStorage.getItem("hpp.preferences")) localStorage.setItem("hpp.preferences", JSON.stringify({ homeMode: "multiple", homeIds: [], autoNext: false })); });
  await page.goto(`${ui}tests/plugins.html`);
  if (process.argv.includes("--playback-handoff-tv")) {
    distributionFiles.set("/distribution/handoff.torrent", videoTorrent(clip, base + "/torrent-video/"));
    const torrentReads = () => upstream.filter(request => request.url.startsWith("/torrent-video/")).length;
    await testTvPlaybackHandoff({ browser, connectPage, dispatch, base, ui, root, report, torrentReads });
    assert.deepEqual(errors, []);
  } else if (process.argv.includes("--playback-handoff-phone")) {
    await testPhonePlaybackHandoff({ browser, connectPage, dispatch, base, ui, root, report });
    assert.deepEqual(errors, []);
  } else if (process.argv.includes("--desktop-remote-navigation")) {
    await testDesktopRemoteNavigation({ browser, connectPage, dispatch, base, ui, root, report });
    assert.deepEqual(errors, []);
  } else if (process.argv.includes("--android-tv") || process.argv.includes("--tv-voice-actions")) {
    await testAndroidTv({ browser, connectPage, dispatch, base, ui, root, report, voiceOnly: process.argv.includes("--tv-voice-actions") });
    assert.deepEqual(errors, []);
  } else if (process.argv.includes("--phone-remote")) {
    await testPhoneRemote({ browser, connectPage, dispatch, ui, root, report });
    assert.deepEqual(errors, []);
  } else if (process.argv.includes("--downloads")) {
    const source = `
      export const meta={id:"fixture.download-ui",name:"离线下载测试源",version:"1.0.0",protocol:1,allowInsecureHttp:true,defaultHeaders:{"X-Fixture-Token":"local-fixture"}};
      const item={id:"movie",title:"离线下载测试影片"};
      const hls={id:"hls",title:"HLS 轨道离线样本"};
      export default ()=>({
        search:{search({query}){return {items:[query.includes("轨道")?hls:item],next:null};}},
        media:{
          getDetail({id}){return {...(id==="hls"?hls:item),playlists:[{id:"main",episodes:[{id:"ep",index:1}]}]};},
          resolvePlayback({mediaId}){
            if (mediaId==="hls") return {
              streams:[{url:${JSON.stringify(base + "/m3u-hls/list.m3u8")},format:"hls"}],
              subtitles:[{url:${JSON.stringify(base + "/test-en.vtt?offline-track=default")},format:"vtt",label:"默认字幕",default:true},
                         {url:${JSON.stringify(base + "/test-zh.vtt?offline-track=selected")},format:"vtt",label:"所选字幕"}],
              audioTracks:[{id:"selected",url:${JSON.stringify(base + "/external-audio.wav?offline-track=selected")},format:"progressive",
                            label:"所选配音",headers:{"X-Audio-Fixture":"audio-owner"}}],
            };
            return {streams:[{url:${JSON.stringify(base + "/download-clip.mp4")},format:"progressive"}]};
          }
        }
      });
    `;
    assert.equal((await dispatch({action:"import",params:{code:source}})).value?.status, "ready");
    try {
      await page.reload();
      const navigation = page.getByRole("navigation", { name:"主导航" });
      await navigation.getByRole("button", { name:"搜索",exact:true }).click();
      const search = page.getByRole("textbox",{name:"搜索所有插件"});
      await search.fill("离线下载测试影片");
      await search.press("Enter");
      await page.getByRole("button", { name:/离线下载测试影片/ }).click();
      await page.getByRole("dialog", { name:"作品详情" }).locator(".hpp-episodes button:not(:disabled)").first().click();
      await page.waitForFunction(() => document.querySelector("video")?.currentTime > 0.1);
      await playerPanel(page, "播放设置");
      const save = page.getByRole("button", {name:"离线下载",exact:true});
      await save.click();
      await page.getByRole("status").filter({hasText:"已加入离线下载"}).waitFor();
      await save.click();
      await page.getByRole("status").filter({hasText:"已加入离线下载"}).waitFor();
      assert.equal((await dispatch({action:"download.list",params:{}})).value.length, 1);
      await page.getByRole("button",{name:"返回",exact:true}).click();
      await navigation.getByRole("button",{name:"我的",exact:true}).click();
      await page.getByRole("button",{name:"下载",exact:true}).click();
      await page.getByRole("button",{name:"边下边播",exact:true}).waitFor();
      await page.getByRole("button",{name:"暂停",exact:true}).click();
      await page.getByRole("button",{name:"继续",exact:true}).waitFor();
      unblockDownload();
      await page.getByRole("button",{name:"继续",exact:true}).click();
      const watch = page.getByRole("button",{name:"播放",exact:true});
      await watch.waitFor();
      assert.equal(upstream.filter(request => request.url === "/download-clip.mp4" && request.range === "bytes=0-262143").length, 0);
      const count = upstream.filter(request => request.url === "/download-clip.mp4").length;
      downloadOffline = true;
      await watch.click();
      await page.getByRole("region",{name:"离线播放器"}).waitFor();
      await page.waitForFunction(() => document.querySelector("video")?.currentTime > 0.2);
      assert.equal(upstream.filter(request => request.url === "/download-clip.mp4").length, count);
      page.once("dialog", dialog => void dialog.accept());
      await page.getByRole("button",{name:"删除",exact:true}).click();
      await page.getByText("还没有离线下载。", {exact:true}).waitFor();
      report.passed.push("离线下载任务去重、暂停、继续、上游失效后实际解码和删除");
      downloadOffline = false;
      await page.getByRole("button",{name:"返回",exact:true}).click();
      await navigation.getByRole("button",{name:"搜索",exact:true}).click();
      await search.fill("HLS 轨道离线样本");
      await search.press("Enter");
      await page.getByRole("button", {name:/HLS 轨道离线样本/}).click();
      await page.getByRole("dialog", { name:"作品详情" }).locator(".hpp-episodes button:not(:disabled)").first().click();
      await page.waitForFunction(() => document.querySelector("video")?.currentTime > 0.1);
      await playerPanel(page, "播放设置");
      await page.getByRole("combobox", {name:"字幕",exact:true}).selectOption({label:"所选字幕"});
      await page.getByRole("combobox", {name:"音轨",exact:true}).selectOption({label:"所选配音"});
      await save.click();
      await page.getByRole("status").filter({hasText:"已加入离线下载"}).waitFor();
      await page.getByRole("button",{name:"返回",exact:true}).click();
      await navigation.getByRole("button",{name:"我的",exact:true}).click();
      await page.getByRole("button",{name:"下载",exact:true}).click();
      const segmented = [
        { path:"/m3u-hls/list.m3u8", format:"hls", title:"HLS 轨道离线样本" },
        { path:"/dash/fixture.mpd", format:"dash", title:"DASH 离线样本" },
      ];
      for (const sample of segmented.filter(sample => sample.format === "dash")) {
        const input = await dispatch({action:"media.open_input",params:{url:base + sample.path,requestId:sample.format + "-offline"}});
        assert(input.ok, JSON.stringify(input));
        assert.equal(input.value.format, sample.format);
        const added = await dispatch({action:"download.add",params:{sessionId:input.value.sessionId,version:input.value.version,title:sample.title}});
        assert(added.ok, JSON.stringify(added));
        await dispatch({action:"media.release",params:{sessionId:input.value.sessionId}});
        await page.getByRole("listitem").filter({hasText:sample.title}).getByRole("button",{name:"播放",exact:true}).waitFor();
      }
      const beforeOffline = upstream.length;
      const hlsJob = (await dispatch({action:"download.list",params:{}})).value.find(job => job.format === "hls");
      await page.getByRole("listitem").filter({hasText:segmented[0].title}).getByRole("button",{name:"播放",exact:true}).waitFor();
      downloadOffline = true;
      const archivedHls = await dispatch({action:"download.open",params:{id:hlsJob.id}});
      assert.equal(archivedHls.value.playback.subtitles[0].label, "所选字幕");
      assert.equal(archivedHls.value.playback.audioTracks[0].label, "所选配音");
      await dispatch({action:"media.release",params:{sessionId:archivedHls.value.sessionId}});
      const reads = [];
      page.on("response", response => {
        if (new URL(response.url()).pathname.startsWith("/hpp/")) reads.push([response.url(), response.status()]);
      });
      for (const sample of segmented) {
        const currentVideo = page.locator("video");
        const previousUrl = await currentVideo.count() ? await currentVideo.evaluate(video => video.currentSrc) : "";
        await page.getByRole("listitem").filter({hasText:sample.title}).getByRole("button",{name:"播放",exact:true}).click();
        await page.waitForFunction(previous => {
          const video = document.querySelector("video");
          return video?.currentSrc && video.currentSrc !== previous && video.currentTime > 0.1;
        }, previousUrl, {timeout: 8000}).catch(async cause => {
          const video = await page.locator("video").evaluate(element => ({
            src:element.currentSrc, ready:element.readyState, time:element.currentTime, error:element.error?.message,
          }));
          throw new Error("Offline " + sample.format + " did not start: " + JSON.stringify({video, reads, errors}), {cause});
        });
        await page.locator("video").evaluate(video => { video.currentTime = 3; });
        await page.waitForFunction(() => document.querySelector("video")?.currentTime >= 3 && !document.querySelector("video")?.seeking);
        if (sample.format === "hls") {
          await page.waitForFunction(() => {
            const video = document.querySelector("video");
            return video?.muted && Array.from(video.textTracks).some(track => track.label === "所选字幕" && track.mode === "showing");
          });
        }
      }
      assert.equal(upstream.length, beforeOffline);
      assert.deepEqual(errors, []);
      report.passed.push("HLS 与 DASH 在上游断开后起播并拖动，HLS 保留用户选择的配音和字幕");
    } finally {
      unblockDownload();
    }
  } else if (process.argv.includes("--library-sync")) {
    await testLibrarySync({ page, browser, connectPage, dispatch, root, ui, report });
    assert.deepEqual(errors, []);
  } else if (process.argv.includes("--preferences")) {
    await testPreferences({ page, browser, dispatch, base, ui, output, report });
  } else if (process.argv.includes("--builtin-proxy")) {
    await testBuiltinProxy({ page, dispatch, base, upstream, report });
    assert.deepEqual(errors, []);
  } else if (process.argv.includes("--media-acceleration")) {
    await testMediaAcceleration({ page, dispatch, base, upstream, report });
    assert.deepEqual(errors, []);
  } else if (process.argv.includes("--plugin-updates")) {
    await testPluginUpdates({ page, browser, connectPage, dispatch, base, ui, distributionFiles, distributionRequests, report });
    assert.deepEqual(errors, []);
  } else if (process.argv.includes("--experience")) {
    await testWatchExperience({ page, browser, dispatch, base, ui, root, output, report });
  } else if (process.argv.includes("--frontend")) {
    await testFrontend({ page, browser, dispatch, base, ui, root, output, report });
  } else if (process.argv.includes("--external-audio")) {
    const source = `
      export const meta={id:"fixture.audio",name:"独立音轨测试源",version:"1.0.0",protocol:1,allowInsecureHttp:true,defaultHeaders:{"X-Fixture-Token":"local-fixture"}};
      const item={id:"movie",title:"独立音轨测试影片"};
      export default hg=>({
        search:{search(){return {items:[item],next:null};}},
        media:{
          getDetail(){return {...item,playlists:[{id:"main",episodes:[{id:"ep",index:1}]}]};},
          resolvePlayback(){return {
            streams:[{url:${JSON.stringify(base + "/clip.mp4")},format:"progressive"}],
            audioTracks:[{id:"dub",url:${JSON.stringify(base + "/external-audio.wav")},format:"progressive",label:"独立配音",headers:{"X-Audio-Fixture":"audio-owner"}}]
          };}
        }
      });
    `;
    assert.equal((await dispatch({action:"import",params:{code:source}})).value?.status, "ready");
    await page.addInitScript(() => {
      const NativeAudio = window.Audio;
      window.Audio = function Audio(...args) {
        const element = new NativeAudio(...args);
        window.externalAudioFixture = element;
        return element;
      };
    });
    await page.reload();
    await page.getByRole("navigation", { name:"主导航" }).getByRole("button", { name:"搜索",exact:true }).click();
    const search = page.getByRole("textbox",{name:"搜索所有插件"});
    await search.fill("独立音轨测试影片");
    await search.press("Enter");
    await page.getByRole("button", { name:/独立音轨测试影片/ }).click();
    await page.getByRole("dialog", { name:"作品详情" }).locator(".hpp-episodes button:not(:disabled)").first().click();
    await page.waitForFunction(() => document.querySelector("video")?.currentTime > 0.1);
    await playerPanel(page, "播放设置");
    const choice = page.getByRole("combobox",{name:"音轨",exact:true});
    await choice.selectOption({label:"独立配音"});
    const synchronized = () => page.waitForFunction(() => {
      const audio = window.externalAudioFixture, video = document.querySelector("video");
      return audio && video && audio.readyState >= 3 && !audio.paused &&
        video.muted && Math.abs(audio.currentTime - video.currentTime) < 0.35;
    });
    await synchronized();
    const beforeSeek = await page.locator("video").evaluate(video => {
      const original = video.currentTime;
      video.pause();
      video.currentTime = 8;
      return original;
    });
    assert(beforeSeek < 8);
    await page.waitForFunction(() => {
      const audio = window.externalAudioFixture;
      return audio.paused && Math.abs(audio.currentTime - 8) < 0.35;
    });
    await page.locator("video").evaluate(async video => {
      video.playbackRate = 1.5;
      await video.play();
    });
    await synchronized();
    await page.evaluate(() => window.externalAudioFixture.dispatchEvent(new Event("waiting")));
    await page.getByRole("status").filter({hasText:"音轨加载中"}).waitFor();
    assert.equal(await page.evaluate(() => window.externalAudioFixture.paused), true);
    await page.evaluate(() => window.externalAudioFixture.dispatchEvent(new Event("canplay")));
    await synchronized();
    assert.equal(await page.evaluate(() => window.externalAudioFixture.playbackRate), 1.5);
    await page.locator("video").evaluate(video => video.pause());
    await page.waitForFunction(() => window.externalAudioFixture.paused);
    await choice.selectOption({label:"视频原声"});
    await page.waitForFunction(() => !document.querySelector("video").muted &&
      !window.externalAudioFixture.getAttribute("src"));
    assert(upstream.some(request => request.url === "/external-audio.wav"));
    assert.deepEqual(errors, []);
    report.passed.push("独立音轨实际解码、定位、缓冲事件后重新同步、1.5 倍速、暂停和恢复原声");
  } else if (process.argv.includes("--ass-subtitles")) {
    const rendererLogs = [];
    page.on("console", message => {
      if (/(ass|wasm|font|worker)/i.test(message.text())) rendererLogs.push(message.text());
    });
    const source = `
      export const meta={id:"fixture.ass",name:"ASS 测试源",version:"1.0.0",protocol:1,allowInsecureHttp:true,defaultHeaders:{"X-Fixture-Token":"local-fixture"}};
      const item={id:"movie",title:"ASS 测试影片"};
      export default hg=>({
        search:{search(){return {items:[item],next:null};}},
        media:{
          getDetail(){return {...item,playlists:[{id:"main",episodes:[{id:"ep",index:1}]}]};},
          resolvePlayback(){return {
            streams:[{url:${JSON.stringify(base + "/clip.mp4")},format:"progressive"}],
            subtitles:[
              {url:${JSON.stringify(base + "/style.ass")},format:"ass",label:"ASS 样式",default:true},
              {url:${JSON.stringify(base + "/test-en.vtt")},format:"vtt",label:"普通字幕"}
            ]
          };}
        }
      });
    `;
    const added = await dispatch({action:"import",params:{code:source}});
    assert.equal(added.value?.status,"ready");
    await page.reload();
    await page.getByRole("navigation", { name:"主导航" }).getByRole("button", { name:"搜索",exact:true }).click();
    const search = page.getByRole("textbox",{name:"搜索所有插件"});
    await search.fill("ASS 测试影片");
    await search.press("Enter");
    await page.getByRole("button", { name:/ASS 测试影片/ }).click();
    await page.getByRole("dialog", { name:"作品详情" }).locator(".hpp-episodes button:not(:disabled)").first().click();
    const canvas = page.locator(".libassjs-canvas");
    const draw = async (time, channel) => {
      await page.waitForFunction(() => document.querySelector("video")?.readyState >= 1);
      await page.locator("video").evaluate((video, time) => { video.pause(); video.currentTime = time; }, time);
      await page.waitForFunction(({time, channel}) => {
        const video = document.querySelector("video"), canvas = document.querySelector(".libassjs-canvas");
        if (!canvas?.width || !canvas.height || !video || Math.abs(video.currentTime - time) > 0.9) return false;
        const rgba = canvas.getContext("2d").getImageData(0, 0, canvas.width, canvas.height).data;
        for (let i = 0; i < rgba.length; i += 4) {
          if (rgba[i + 3] > 127 && rgba[i + channel] > 192 && rgba[i + 1 - channel] < 64) return true;
        }
        return false;
      }, {time, channel}, {timeout: 6000}).catch(async error => {
        const state = await page.evaluate(() => {
          const video = document.querySelector("video"), canvas = document.querySelector(".libassjs-canvas");
          return {time:video?.currentTime, paused:video?.paused, canvas:canvas ? [canvas.width, canvas.height] : null};
        });
        throw new Error(`ASS draw at ${time}: ${JSON.stringify({state, rendererLogs, asset:upstream.some(request => request.url === "/style.ass"), errors})}`, {cause:error});
      });
      return canvas.evaluate(element => element.toDataURL());
    };
    const first = await draw(1.2, 0);
    const afterSeek = await draw(8.1, 1);
    assert.notEqual(first, afterSeek);
    await playerPanel(page, "播放设置");
    await page.getByRole("combobox",{name:"字幕",exact:true}).selectOption({label:"普通字幕"});
    await canvas.waitFor({state:"detached"});
    await page.getByRole("combobox",{name:"字幕",exact:true}).selectOption({label:"ASS 样式"});
    await canvas.waitFor();
    await page.getByRole("combobox",{name:"字幕",exact:true}).selectOption({label:"字幕关闭"});
    await canvas.waitFor({state:"detached"});
    assert(upstream.some(req => req.url === "/style.ass"));
    assert.deepEqual(errors, []);
    report.passed.push("ass_seek_switch_disposes_renderer：ASS 实际绘制、拖动、切换 VTT 与关闭时清理");
  } else if (process.argv.includes("--external-playback")) {
    const rtsp = "rtsp://media.example/live";
    const source = `
      export const meta={id:"fixture.ext",name:"外部播放测试",version:"1.0.0",protocol:1,allowInsecureHttp:true,defaultHeaders:{"X-Fixture-Token":"local-fixture"}};
      const item={id:"movie",title:"外部播放夹具"};
      export default hg=>({
        search:{search(){return {items:[item],next:null};}},
        media:{
          getDetail(){return {...item,playlists:[{id:"main",episodes:[{id:"ep",index:1}]}]};},
          resolvePlayback(){return {streams:[
            {kind:"external",url:${JSON.stringify(rtsp)},label:"RTSP"},
            {url:${JSON.stringify(base + "/clip.mp4")},format:"progressive",label:"普通视频"}
          ]};}
        }
      });
    `;
    const added = await dispatch({action:"import",params:{code:source}});
    assert.equal(added.value?.status,"ready");
    await page.reload();
    await page.getByRole("navigation", { name:"主导航" }).getByRole("button", { name:"搜索",exact:true }).click();
    const search = page.getByRole("textbox",{name:"搜索所有插件"});
    await search.fill("外部播放夹具");
    await search.press("Enter");
    await page.getByRole("button", { name:/外部播放夹具/ }).click();
    await page.getByRole("dialog", { name:"作品详情" }).locator(".hpp-episodes button:not(:disabled)").first().click();
    await page.waitForFunction(() => document.querySelector("video")?.currentTime >= 1);
    await playerPanel(page,"播放设置");
    const streams = page.getByRole("combobox", {name:"源播放流"});
    const confirmation = page.getByRole("region",{name:"外部播放确认"});
    await streams.selectOption({label:"RTSP"});
    await confirmation.getByRole("button",{name:"取消",exact:true}).click();
    assert.deepEqual(await page.evaluate(() => window.__HPP_TEST_OPENED_URLS__), []);
    await streams.selectOption({label:"RTSP"});
    await page.evaluate(() => { window.__HPP_TEST_EXTERNAL_ERROR__ = true; });
    await confirmation.getByRole("button",{name:"打开",exact:true}).click();
    await confirmation.getByRole("status").getByText("没有可用的系统处理程序").waitFor();
    await confirmation.getByRole("button",{name:"复制",exact:true}).waitFor();
    await page.evaluate(() => { window.__HPP_TEST_EXTERNAL_ERROR__ = false; });
    await confirmation.getByRole("button",{name:"打开",exact:true}).evaluate(button => { button.click(); button.click(); });
    await confirmation.getByText("已交给系统打开。").waitFor();
    assert.deepEqual(await page.evaluate(() => window.__HPP_TEST_OPENED_URLS__), [rtsp, rtsp]);
    assert.deepEqual(errors, []);
    report.passed.push("普通视频优先，外部线路取消无调用，确认单次交接与失败后复制");
  } else if (process.argv.includes("--open-media")) {
    await page.getByRole("navigation", { name: "主导航" }).getByRole("button", { name: "设置", exact: true }).click();
    await page.getByRole("button", { name: "打开", exact: true }).click();
    const address = page.getByRole("textbox", { name: "媒体地址" });
    const play = page.getByRole("button", { name: "播放", exact: true }).first();
    await address.fill("file:///outside-selection.mp4");
    await play.click();
    await page.getByRole("alert").waitFor();
    assert.equal(await address.inputValue(), "file:///outside-selection.mp4");
    await address.fill(base + "/m3u-clip.mp4");
    await play.click();
    await page.waitForFunction(() => document.querySelector("video")?.currentTime >= 1);
    const previous = await page.locator("video").getAttribute("src");
    await address.fill(base + "/m3u-hls/list.m3u8");
    await play.click();
    await page.waitForFunction(old => {
      const video = document.querySelector("video");
      return video?.getAttribute("src") !== old && video?.currentTime >= 1;
    }, previous);
    assert(upstream.some(req => req.url === "/m3u-hls/segment.m4s"));
    assert.deepEqual(errors, []);
    const previousHls = await page.locator("video").getAttribute("src");
    await address.fill(base + "/dash/fixture.mpd");
    await play.click();
    await page.waitForFunction(old => {
      const video = document.querySelector("video");
      return video?.getAttribute("src") !== old && video?.currentTime >= 1;
    }, previousHls);
    assert(upstream.some(req => req.url === "/dash/init.mp4"));
    assert(upstream.some(req => req.url === "/dash/segment.m4s"));
    assert.deepEqual(errors, []);
    report.passed.push("打开媒体保留错误地址，随后实际播放普通视频、HLS 和 DASH");
  } else if (process.argv.includes("--torrent-playback")) {
    distributionFiles.set("/distribution/fixture.torrent", videoTorrent(clip, base + "/torrent-video/"));
    const source = `
      export const meta = {id:"fixture.bt",name:"BT 测试源",version:"1.0.0",protocol:1,allowInsecureHttp:true};
      const item = {id:"movie",title:"BT 合成影片"};
      export default hg => ({
        search: { search() { return { items:[item],next:null }; } },
        media: {
          getDetail() { return {...item,playlists:[{id:"main",episodes:[{id:"ep",index:1,label:"测试片段"}]}]}; },
          resolvePlayback() {
            if (!hg.env.features.includes("playback.torrent")) throw new hg.PluginError("UNSUPPORTED", "BT feature missing");
            return {streams:[{kind:"torrent",url:${JSON.stringify(base + "/distribution/fixture.torrent")},label:"BT"}]};
          },
        },
      });
    `;
    const imported = await dispatch({ action: "import", params: { code: source } });
    assert.equal(imported.value?.status, "ready", JSON.stringify(imported));
    await dispatch({action:"proxy.plugin.set",params:{id:"fixture.bt",mode:"direct"}});
    await page.reload();
    await page.getByRole("navigation", { name: "主导航" }).getByRole("button", { name: "搜索", exact: true }).click();
    await page.getByRole("textbox", { name: "搜索所有插件" }).fill("BT 合成影片");
    await page.getByRole("textbox", { name: "搜索所有插件" }).press("Enter");
    await page.getByRole("button", { name: /BT 合成影片/ }).click();
    await page.getByRole("dialog", { name: "作品详情" }).locator(".hpp-episodes button:not(:disabled)").first().click();
    const bt = page.getByRole("button", { name: "播放 BT", exact: true });
    await bt.click();
    const files = page.getByRole("region", { name: "选择种子文件", exact: true });
    await files.getByRole("button", { name: "取消", exact: true }).click();
    await files.waitFor({ state: "detached" });
    assert.equal(upstream.filter(req => req.url.startsWith("/torrent-video/")).length, 0);
    await bt.click();
    await files.getByRole("button", { name: /second\.mp4/ }).click();
    await page.waitForFunction(() => document.querySelector("video")?.currentTime >= 1);
    assert(upstream.some(request => request.url.endsWith("/second.mp4")), JSON.stringify(upstream));
    await playerPanel(page, "播放设置");
    await page.getByRole("button", {name:"离线下载",exact:true}).click();
    await page.getByRole("status").filter({hasText:"已加入离线下载"}).waitFor();
    await page.getByRole("button",{name:"返回",exact:true}).click();
    await page.getByRole("navigation",{name:"主导航"}).getByRole("button",{name:"我的",exact:true}).click();
    await page.getByRole("button",{name:"下载",exact:true}).click();
    await page.getByRole("button",{name:"播放",exact:true}).click();
    await page.getByRole("region",{name:"离线播放器"}).waitFor();
    await page.waitForFunction(() => document.querySelector("video")?.currentTime > 0.3);
    assert.deepEqual(errors, []);
    report.passed.push("BT 点播线路、取消文件选择、选文件、Range 实际播放和显式保存后的离线播放");
  } else if (process.argv.includes("--m3u-import")) {
    distributionFiles.set("/distribution/channels.m3u", [
      "#EXTM3U",
      '#EXTINF:-1 tvg-id="news" group-title="新闻",合成新闻',
      "../m3u-clip.mp4",
      '#EXTINF:-1 tvg-id="sports" group-title="体育",合成体育',
      "../m3u-hls/list.m3u8",
    ].join("\n"));
    await openPluginCenter(page);
    await importTab(page);
    await page.getByRole("textbox", { name: "来源地址", exact: true }).fill(`${base}/distribution/channels.m3u`);
    await page.getByRole("button", { name: "读取", exact: true }).click();
    const preview = page.getByRole("region", { name: "读取预览", exact: true });
    await preview.getByText("已识别为 M3U 直播列表", { exact: true }).waitFor();
    await preview.getByRole("button", { name: "订阅 · M3U 直播列表", exact: true }).click();
    await page.getByRole("button", { name: "刷新订阅 · M3U 直播列表", exact: true }).waitFor();
    await preview.getByRole("button", { name: "导入所选（1）", exact: true }).click();
    await page.getByRole("region", { name: "插件导入结果" }).getByText("M3U 直播列表 · 已安装并启用", { exact: true }).waitFor();
    await page.getByRole("button", { name: "返回", exact: true }).click();
    await page.getByRole("navigation", { name: "主导航" }).getByRole("button", { name: "分类", exact: true }).click();
    await page.getByRole("button", { name: "直播 · M3U 直播列表", exact: true }).click();
    const groups = page.getByRole("group", { name: "频道分组" });
    await groups.getByRole("button", { name: "新闻" }).click();
    await page.getByRole("button", { name: "合成新闻", exact: true }).click();
    await page.waitForFunction(() => document.querySelector("video")?.currentTime >= 1);
    assert(upstream.some(request => request.url === "/m3u-clip.mp4"));
    await groups.getByRole("button", { name: "体育" }).click();
    await page.getByRole("button", { name: "合成体育", exact: true }).click();
    await page.waitForFunction(() => document.querySelector("video")?.currentTime >= 1);
    assert(upstream.some(request => request.url === "/m3u-hls/segment.m4s"));
    assert.deepEqual(errors, []);
    report.passed.push("M3U 导入、保存订阅、按组切换频道、实际 MP4 和 HLS 播放");
  } else if (process.argv.includes("--collection-import")) {
    await testPluginCollection({ page, dispatch, base, distributionFiles, delayedDownloads, report });
  } else if (process.argv.includes("--import-auto")) {
    await openPluginCenter(page);
    await importTab(page);
    const read = page.locator(".hpp-distribution-location").getByRole("button", { name: "读取", exact: true });
    const reading = page.getByRole("status").filter({ hasText: "正在读取插件…" });
    const preview = page.getByRole("region", { name: "读取预览", exact: true });
    const address = page.getByRole("textbox", { name: "来源地址", exact: true });
    const kind = page.getByRole("combobox", { name: "来源类型", exact: true });
    assert.equal(await kind.inputValue(), "auto");
    const tvboxPath = "/distribution/tvbox";
    distributionFiles.set(tvboxPath, JSON.stringify({ name:"测试配置", sites:[{ key:"sample",name:"测试片源",type:1,api:"./vod" }] }));
    await address.fill(base + tvboxPath);
    let releaseRead;
    delayedDownloads.set(tvboxPath, new Promise(resolve => { releaseRead = resolve; }));
    try {
      await read.click();
      await reading.waitFor({ timeout: 4000 });
    } finally {
      delayedDownloads.delete(tvboxPath);
      releaseRead();
    }
    await preview.getByText("已识别为 TVBox 源", { exact: true }).waitFor();
    await reading.waitFor({ state: "hidden" });
    assert.equal(distributionRequests.filter(request => request.path === tvboxPath).length, 1);
    await preview.getByRole("button", { name: "订阅 · 测试配置" }).click();
    const refreshed = page.getByRole("button", { name: "刷新订阅 · 测试配置" });
    await refreshed.waitFor();
    const state = await dispatch({ action: "updates.state", params: {} });
    assert.equal(state.value.subscriptions[0].kind, "tvbox");
    await kind.selectOption("hpp");
    await preview.waitFor({ state: "detached" });
    await read.click();
    await preview.getByText(/需要 plugins 数组/).waitFor();
    await refreshed.click();
    await preview.getByRole("checkbox", { name: "选择 测试片源" }).waitFor();
    await kind.selectOption("auto");
    const code = (await readFile(join(root, "tests/fixtures/plugin-local.js"), "utf8")).replaceAll("__FIXTURE_BASE__", base);
    await page.locator("summary").filter({ hasText: "粘贴内容" }).click();
    await page.getByRole("textbox", { name: "来源内容", exact: true }).fill(code);
    await page.locator(".plugin-local-import details").getByRole("button", { name: "读取", exact: true }).click();
    await preview.getByText("已识别为 FreeTV 插件", { exact: true }).waitFor();
    assert.deepEqual((await dispatch({ action: "list", params: {} })).value, []);
    await preview.getByRole("checkbox", { name: "仅安装，暂不启用" }).check();
    await preview.getByRole("button", { name: "导入所选（1）", exact: true }).click();
    await page.getByRole("region", { name: "插件导入结果" }).getByText(/已安装，未启用/).waitFor();
    const toast = page.locator(".hpp-import-toast");
    await toast.getByRole("status").getByText("成功 1 项 · 失败 0 项", { exact: true }).waitFor();
    await toast.getByRole("button", { name: "关闭导入通知", exact: true }).click();
    report.passed.push("Default automatic type, one fetch for an extensionless TVBox URL, saved concrete subscription kind, manual override and staged pasted code");
    await installedTab(page);
    const installedFilter = page.getByRole("searchbox", { name: "查找来源或订阅", exact: true });
    await installedFilter.fill("过滤掉新来源");
    await importTab(page);

    distributionFiles.set("/distribution/miru/index.json", JSON.stringify([
      { package: "fixture.video", name: "Miru 影视夹具", version: "v1.0.0", type: "bangumi", url: "fixture.video.js" },
      { package: "fixture.missing", name: "Miru 缺失夹具", version: "v1.0.0", type: "bangumi", url: "fixture.missing.js" },
      { package: "fixture.manga", name: "Miru 漫画夹具", version: "v1.0.0", type: "manga", url: "fixture.manga.js" },
    ]));
    const miruScript = "/distribution/miru/repo/fixture.video.js";
    distributionFiles.set(miruScript, `// ==MiruExtension==
// @name Miru 影视夹具
// @package fixture.video
// @version v1.0.0
// @type bangumi
// @webSite ${base}
// ==/MiruExtension==
const headers = { "X-Fixture-Token": "local-fixture" };
export default class extends Extension {
  async latest(page) { return page === 1 ? this.search("") : []; }
  async search(kw) {
    const data = await this.request("/search", { queryParameters: { query: kw }, headers });
    return data.items.map(({id, cover}) => ({ url:id, title:"Miru 合成影像", cover, headers }));
  }
  async detail() { return { title:"Miru 合成影像", episodes:[{title:"正片", urls:[{name:"普通视频",url:"/clip.mp4"},{name:"HLS 视频",url:"/hls/list.m3u8"}]}] }; }
  async watch(url) { return { type:url.endsWith(".mp4") ? "mp4" : "hls", url, headers }; }
}`);
    const miruUrl = `${base}/distribution/miru/index.json`;
    const tvboxUrl = `${base}/distribution/batch-tvbox`;
    const missingUrl = `${base}/distribution/missing-list`;
    distributionFiles.set("/distribution/batch-tvbox", JSON.stringify({
      name: "批量夹具", sites: [{ key: "batch", name: "批量片源", type: 1, api: "./vod" }],
    }));
    const addresses = `  ${tvboxUrl}\n\n${missingUrl}\n${miruUrl}\n${tvboxUrl}  `;
    await address.fill(addresses);
    assert.equal(await address.inputValue(), addresses);
    await read.click();
    await preview.getByText("已识别为 TVBox 源、Miru 扩展", { exact: true }).waitFor();
    await preview.getByText(/HTTP 404/).waitFor();
    assert.equal(await preview.getByRole("checkbox", { name: "选择 Miru 漫画夹具" }).isDisabled(), true);
    assert.equal(distributionRequests.filter(request => request.path === "/distribution/batch-tvbox").length, 1);
    assert.equal(distributionRequests.some(request => request.path.includes("/miru/repo/")), false);
    await preview.getByRole("button", { name: "全部订阅（2）", exact: true }).click();
    await page.getByRole("button", { name: "刷新订阅 · 批量夹具", exact: true }).waitFor();
    const saved = JSON.parse(await readFile(join(data, "updates.json"), "utf8"));
    assert.deepEqual(saved.subscriptions.map(({ location, kind }) => [location, kind]), [
      [`${base}/distribution/tvbox`, "tvbox"], [tvboxUrl, "tvbox"], [miruUrl, "miru"],
    ]);
    assert.equal((await dispatch({ action: "list", params: {} })).value.length, 1);
    report.passed.push("One paste and one save for mixed subscription lists, blank lines, duplicate URLs and partial read errors, with subscriptions persisted before plugin installation");
    await preview.getByRole("checkbox", { name: "仅安装，暂不启用", exact: true }).check();
    let releaseDownload;
    delayedDownloads.set(miruScript, new Promise(resolve => { releaseDownload = resolve; }));
    const rail = page.getByRole("navigation", { name: "主导航" });
    const importProgress = page.getByRole("region", { name: "导入进度", exact: true });
    await preview.getByRole("button", { name: "导入所选（3）", exact: true }).click();
    try {
      await importProgress.getByText(/已处理 [12] \/ 3/).waitFor();
      await page.getByRole("button", { name: "返回", exact: true }).click();
      await rail.getByRole("button", { name: "搜索", exact: true }).click();
      await page.getByRole("textbox", { name: "搜索所有插件" }).fill("Miru");
      assert.equal(await importProgress.isVisible(), false);
      assert.equal(await toast.isVisible(), false);
    } finally {
      delayedDownloads.delete(miruScript);
      releaseDownload();
    }
    await toast.getByRole("status").getByText("成功 2 项 · 失败 1 项", { exact: true }).waitFor();
    assert.equal(await page.getByRole("textbox", { name: "搜索所有插件" }).inputValue(), "Miru");
    await toast.getByRole("button", { name: "去重试", exact: true }).click();
    const importResult = page.getByRole("region", { name: "插件导入结果", exact: true });
    const retryImport = importResult.getByRole("button", { name: "重试（1）", exact: true });
    await retryImport.waitFor({ timeout: 5000 });
    await importResult.getByText(/Miru 缺失夹具 · .*HTTP 404/).waitFor();
    const beforeRetry = (await dispatch({ action: "list", params: {} })).value;
    const retryStart = distributionRequests.length;
    const missingScript = "/distribution/miru/repo/fixture.missing.js";
    await retryImport.click({ timeout: 5000 });
    await toast.getByRole("status").getByText("成功 2 项 · 失败 1 项", { exact: true }).waitFor();
    assert.deepEqual(distributionRequests.slice(retryStart).map(request => request.path), [missingScript]);

    distributionFiles.set(missingScript, distributionFiles.get(miruScript)
      .replace("@package fixture.video", "@package fixture.missing")
      .replace("@name Miru 影视夹具", "@name Miru 缺失夹具")
      .replace("Miru 合成影像", "Miru 重试成功影像"));
    delayedDownloads.set(missingScript, new Promise(resolve => { releaseDownload = resolve; }));
    try {
      await retryImport.click();
      await importProgress.getByText("已处理 0 / 1", { exact: true }).waitFor();
      await page.getByRole("button", { name: "返回", exact: true }).click();
      await rail.getByRole("button", { name: "搜索", exact: true }).click();
    } finally {
      delayedDownloads.delete(missingScript);
      releaseDownload();
    }
    await toast.getByRole("status").getByText("成功 3 项 · 失败 0 项", { exact: true }).waitFor();
    assert.deepEqual(distributionRequests.slice(retryStart).map(request => request.path), [missingScript, missingScript]);
    const afterRetry = (await dispatch({ action: "list", params: {} })).value;
    assert.equal(afterRetry.length, beforeRetry.length + 1);
    for (const plugin of beforeRetry) {
      assert.equal(afterRetry.find(item => item.meta.id === plugin.meta.id).revision, plugin.revision);
    }
    await toast.getByRole("button", { name: "查看", exact: true }).click();
    await importResult.getByText("Miru 缺失夹具 · 已安装，未启用", { exact: true }).waitFor();
    assert.equal(await retryImport.count(), 0);
    await importResult.getByRole("button", { name: "已安装", exact: true }).click();
    await page.getByRole("button", { name: "查看 Miru 影视夹具 的设置与日志", exact: true }).waitFor();
    assert.equal(await installedFilter.inputValue(), "");
    report.passed.push("Batch import and failed-item retries survive navigation, preserve install-only mode and successful revisions, and update the cumulative result and installed list");
    const miruSwitch = page.getByRole("switch", { name: "启用 Miru 影视夹具", exact: true });
    await page.getByRole("switch", { name: "启用 Miru 影视夹具", exact: true, checked: false }).waitFor();
    const disabledTrack = await miruSwitch.evaluate(node => getComputedStyle(node).backgroundColor);
    await miruSwitch.click();
    await page.getByRole("switch", { name: "启用 Miru 影视夹具", exact: true, checked: true }).waitFor();
    assert.notEqual(await miruSwitch.evaluate(node => getComputedStyle(node).backgroundColor), disabledTrack);
    report.passed.push("Enabled and disabled plugin switches have distinct tracks and preserve their checked states");
    await importTab(page);
    await importResult.getByText("Miru 影视夹具 · 已安装，未启用", { exact: true }).waitFor();
    await address.fill(miruUrl);
    await read.click();
    await preview.getByRole("checkbox", { name: "选择 Miru 缺失夹具" }).uncheck();
    delayedDownloads.set(miruScript, new Promise(resolve => { releaseDownload = resolve; }));
    try {
      await preview.getByRole("button", { name: "导入所选（1）", exact: true }).click();
      await importProgress.getByRole("button", { name: "取消", exact: true }).click();
      await toast.getByRole("status").getByText("成功 0 项 · 失败 0 项 · 已取消 1 项", { exact: true }).waitFor();
    } finally {
      delayedDownloads.delete(miruScript);
      releaseDownload();
    }
    assert.equal(await retryImport.count(), 0);
    assert.equal((await dispatch({ action: "list", params: {} })).value.length, 4);
    report.passed.push("An explicit cancellation stops the active import and reports the cancelled count without removing installed sources");
    await page.getByRole("button", { name: "返回", exact: true }).click();
    await rail.getByRole("button", { name: "搜索", exact: true }).click();
    await page.getByRole("textbox", { name: "搜索所有插件" }).fill("Miru");
    await page.locator(".hpp-search").getByRole("button", { name: "搜索", exact: true }).click();
    await page.getByRole("button", { name: /Miru 合成影像/ }).click();
    await page.getByRole("dialog", { name: "作品详情" }).locator(".hpp-episodes button:not(:disabled)").first().click();
    await page.waitForFunction(() => document.querySelector(".mode-full video")?.currentTime > 0.2);
    assert(upstream.some(request => request.url === "/search?query=Miru"));
    assert(upstream.some(request => request.url === "/clip.mp4"));
    await chooseEpisode(page, "HLS 视频");
    await page.waitForFunction(() => document.querySelector(".mode-full video")?.currentTime > 0.2);
    assert(upstream.some(request => request.url === "/hls/segment.m4s"));
    report.passed.push("Miru index import, unsupported entry preview, search, MP4 decoding and HLS episode playback via the media proxy");
  } else if (process.argv.includes("--downgrade-import")) {
    await openPluginCenter(page);
    await importTab(page, "自动识别");
    const address = page.getByRole("textbox", { name: "来源地址", exact: true });
    const read = page.locator(".hpp-distribution-location").getByRole("button", { name: "读取", exact: true });
    const preview = page.getByRole("region", { name: "读取预览", exact: true });
    const importResult = page.getByRole("region", { name: "插件导入结果", exact: true });
    const toast = page.locator(".hpp-import-toast");
    const makeDowngradePlugin = (version, broken) => `export const meta = {
  id: "fixture.downgrade-ui",
  name: "降级测试源",
  version: "${version}",
  protocol: 1,
  allowInsecureHttp: true,
  defaultHeaders: { "X-Fixture-Token": "local-fixture" },
};
export default () => ({
  catalog: {
    async getCategories() {
      ${broken ? 'throw new Error("v2.0.0 broken");' : 'return [{ id: "main", label: "电影" }];'}
    },
    async list() {
      return { items: [{ id: "one", title: "测试片源", type: "movie" }] };
    },
  },
  media: {
    async getDetail({ id }) {
      return { id, title: "测试片源", playlists: [{ id: "p", episodes: [{ id: "ep", index: 1 }] }] };
    },
    async resolvePlayback() {
      return { streams: [{ url: ${JSON.stringify(base + "/clip.mp4")}, format: "progressive" }] };
    },
  },
});`;
    distributionFiles.set("/distribution/downgrade-v2.js", makeDowngradePlugin("2.0.0", true));
    distributionFiles.set("/distribution/downgrade-v1.js", makeDowngradePlugin("1.0.0", false));
    await address.fill(`${base}/distribution/downgrade-v2.js`);
    await read.click();
    await preview.getByRole("checkbox", { name: "仅安装，暂不启用", exact: true }).uncheck();
    await preview.getByRole("button", { name: "导入所选（1）", exact: true }).click();
    await importResult.getByText("降级测试源 · 已安装并启用", { exact: true }).waitFor();
    if (await toast.getByRole("button", { name: "关闭导入通知", exact: true }).isVisible()) {
      await toast.getByRole("button", { name: "关闭导入通知", exact: true }).click();
    }

    await address.fill(`${base}/distribution/downgrade-v1.js`);
    await read.click();
    await preview.getByText("更低版本", { exact: true }).waitFor();
    await preview.getByRole("button", { name: "对比差异", exact: true }).waitFor();
    await preview.getByRole("button", { name: "隔离试测", exact: true }).waitFor();
    const confirmBox = preview.getByRole("checkbox", { name: "允许导入更低版本", exact: true });
    assert.equal(await confirmBox.isChecked(), false);
    await preview.getByRole("button", { name: "导入所选（1）", exact: true }).click();
    await toast.getByRole("status").getByText("成功 0 项 · 失败 0 项 · 待确认降级 1 项", { exact: true }).waitFor();
    await toast.getByRole("button", { name: "去确认", exact: true }).click();

    await importResult.getByText("需确认降级（1）", { exact: true }).waitFor();
    await importResult.getByText(/v1\.0\.0 低于已安装 v2\.0\.0/).waitFor();
    await importResult.getByRole("button", { name: "对比差异", exact: true }).click();
    await importResult.getByText(/源码行级差异/).waitFor();
    await importResult.locator(".import-compare-panel").getByRole("button", { name: "隔离试测", exact: true }).click();
    await importResult.getByText("待导入版本在隔离试测中可用，当前版本异常或未通过抽查", { exact: true }).waitFor();
    await importResult.locator(".import-compare-panel").getByRole("button", { name: "确认降级覆盖", exact: true }).click();

    await importResult.getByText("降级测试源 · 已降级覆盖 v2.0.0 → v1.0.0（已启用）", { exact: true }).waitFor();
    await importResult.getByRole("button", { name: "立即抽查", exact: true }).click();
    await importResult.locator(".source-check-label[data-state='available']").waitFor();
    await importResult.getByRole("button", { name: "回退到 v2.0.0", exact: true }).click();
    await importResult.getByText("降级测试源 · 已回退到 v2.0.0", { exact: true }).waitFor();
    const afterRestore = (await dispatch({ action: "list", params: {} })).value.find(p => p.meta.id === "fixture.downgrade-ui");
    assert.equal(afterRestore.meta.version, "2.0.0");
    report.passed.push("Downgrade import shows preview badges, moves unconfirmed downgrades into result confirmation with diff/sandbox probe, and supports quick check and rollback");
  } else if (process.argv.includes("--source-management")) {
    await testSourceManagement({ page, browser, dispatch, base, distributionFiles, output, report });
  } else if (process.argv.includes("--plugin-sync")) {
    await testPluginSync({ page, dispatch, root, report });
  } else if (process.argv.includes("--browsing")) {
    await testPluginBrowsing({ page, dispatch, root, output, report, rail: page.getByRole("navigation", {name:"主导航"}) });
  } else if (process.argv.includes("--type-category")) {
    await testTypeCategory({ page, dispatch, root, output, report, rail: page.getByRole("navigation", {name:"主导航"}) });
    assert.deepEqual(errors, []);
  } else if (process.argv.includes("--aggregate-search")) {
    await testPluginAggregateSearch({ browser, connectPage, dispatch, root, ui, base, report });
    assert.deepEqual(errors, []);
  } else if (process.argv.some(arg => ['--social','--extra','--feed','--switch','--resolvers'].includes(arg))) {
    const suites = {'--social':testPluginSocial,'--extra':testPluginExtraContent,'--feed':testPluginFeed,'--switch':testPluginSourceSwitch,'--resolvers':testResolverPreferences};
    for (const [flag, suite] of Object.entries(suites)) if (process.argv.includes(flag)) await suite({page,dispatch,root,base,output,report,rail:page.getByRole('navigation',{name:'主导航'})});
  } else {
  await openPluginCenter(page);
  await importTab(page, "FreeTV 插件");
  const code = (await readFile(join(root, "tests/fixtures/plugin-local.js"), "utf8")).replaceAll("__FIXTURE_BASE__", base);
  await pasteSource(page, code);
  await installedTab(page);
  assert.equal((await dispatch({ action: "list", params: {} })).value[0].status, "ready"); report.passed.push("Import evaluates the module, discovers capabilities, initializes endpoint and persists installation");
  await page.screenshot({ path: join(output, "management-dark.png") });
  await page.getByRole("button", { name: /查看 .* 的设置与日志/ }).click();
  await page.getByRole("button", { name: "探测线路", exact: true }).click();
  await page.getByText(/本机测试线路 · 可达/).waitFor();
  await page.getByRole("button", { name: "刷新线路", exact: true }).click();
  const displayNameSetting = page.locator(".hpp-setting").filter({ has: page.getByLabel("展示名称", { exact: true }) });
  await displayNameSetting.getByLabel("展示名称", { exact: true }).fill("重命名虚构影院");
  await displayNameSetting.getByRole("button", { name: "保存", exact: true }).click();
  await page.getByLabel("展示名称", { exact: true }).waitFor();
  await page.getByRole("button", { name: "返回", exact: true }).click();
  await page.getByRole("button", { name: "搜索", exact: true }).first().click();
  await page.getByRole("textbox", { name: "搜索所有插件" }).fill("虚构"); await page.locator(".hpp-search").getByRole("button", { name: "搜索", exact: true }).click();
  await page.getByText("合成影像 · FreeTV", { exact: true }).waitFor();
  await page.waitForFunction(() => document.querySelector(".legacy-search-poster img")?.naturalWidth > 0);
  await page.screenshot({ path: join(output, "library-dark.png") });
  await page.evaluate(() => document.documentElement.classList.add("theme-light")); await page.screenshot({ path: join(output, "library-light.png") }); await page.evaluate(() => document.documentElement.classList.remove("theme-light"));
  await page.getByRole("button", { name: /合成影像/ }).click();
  await page.getByRole("dialog",{name:"作品详情"}).locator(".hpp-episodes button:not(:disabled)").first().click();
  await page.waitForFunction(() => document.querySelector('.mode-full video')?.currentTime > 0.2);
  await chooseEpisode(page, '普通视频'); await page.waitForFunction(() => document.querySelector("video")?.currentTime > 0.5);
  await page.evaluate(() => { document.querySelector("video").currentTime = 3; }); await page.waitForFunction(() => document.querySelector("video")?.currentTime > 3.2);
  await page.getByLabel("源播放流", { exact: true }).selectOption("1");
  await page.waitForFunction(() => document.querySelector('[aria-label="源播放流"]')?.value === "1" && !document.querySelector('[aria-label="源播放流"]').disabled);
  await page.waitForFunction(() => document.querySelector("video")?.currentTime > 3);
  await page.getByLabel("源播放线路", { exact: true }).selectOption("source-backup");
  await page.waitForFunction(() => document.querySelector('[aria-label="源播放线路"]')?.value === "source-backup" && !document.querySelector('[aria-label="源播放线路"]').disabled);
  await page.waitForFunction(() => document.querySelector("video")?.currentTime > 3);
  assert.equal(await page.getByLabel("源播放线路", { exact: true }).inputValue(), "source-backup");
  await page.screenshot({ path: join(output, "playback-options.png") });
  // Simulate fatal decoder errors while keeping all media synthetic and deterministic.
  await page.evaluate(() => document.querySelector("video").dispatchEvent(new Event("error")));
  await page.waitForFunction(() => document.querySelector('[aria-label="源播放流"]')?.value === "0" && !document.querySelector('[aria-label="源播放流"]').disabled && document.querySelector("video")?.currentTime > 3);
  await page.evaluate(() => document.querySelector("video").dispatchEvent(new Event("error")));
  await page.waitForFunction(() => document.querySelector('[aria-label="源播放流"]')?.value === "1" && !document.querySelector('[aria-label="源播放流"]').disabled && document.querySelector("video")?.currentTime > 3);
  await page.evaluate(() => document.querySelector("video").dispatchEvent(new Event("error")));
  await page.getByRole("alert").filter({hasText:"已尝试可用播放流"}).waitFor();
  report.passed.push("A fatal playback failure refreshes once, tries each remaining candidate once, then stops without a retry loop");
  report.passed.push("Search through native HTTP, provider-protected cover, settings reinitialization, detail, progressive decode and seek");
  await chooseEpisode(page, 'HLS 清单'); await page.waitForFunction(() => document.querySelector("video")?.currentTime > 0.5);
  assert.equal(await page.getByLabel("源播放线路", { exact: true }).inputValue(), "source-backup");
  await page.screenshot({ path: join(output, "hls-playing.png") }); report.passed.push("Actual HLS playback through rewritten init segment and media fragment");
  await page.getByRole("button", { name: "刷新", exact: true }).click(); await page.waitForFunction(() => document.querySelector("video")?.currentTime > 0.5);
  const choiceResolver = `export const meta={id:"fixture.selection-resolver",name:"选择测试解析器",kind:"resolver",matches:["127.0.0.1"],version:"1.0.0",protocol:1,allowInsecureHttp:true,defaultHeaders:{"X-Fixture-Token":"local-fixture"}};
    export default hg=>({resolver:{async resolve(p){
      if(p.serverId&&!["resolver-main","resolver-backup"].includes(p.serverId))throw new Error("源线路误传给解析器");
      await hg.storage.set("lastPlayback",p);
      return {servers:[{id:"resolver-main",label:"解析主线"},{id:"resolver-backup",label:"解析备用"}],streams:[
        {url:"${base}/clip.mp4",format:"progressive",label:"解析 720p",serverId:p.serverId||"resolver-main"},
        {url:"${base}/clip.mp4",format:"progressive",label:"解析 1080p",serverId:p.serverId||"resolver-main"}
      ]};
    }}});`;
  assert((await dispatch({ action:"import", params:{ code:choiceResolver } })).ok);
  await page.evaluate(() => window.dispatchEvent(new Event("hpp.changed")));
  await chooseEpisode(page, '解析器播放');
  await page.waitForFunction(() => document.querySelector("video")?.currentTime > 0.5);
  await page.getByLabel("解析器播放流", { exact:true }).selectOption("1");
  await page.waitForFunction(() => document.querySelector('[aria-label="解析器播放流"]')?.value === "1" && !document.querySelector('[aria-label="解析器播放流"]').disabled);
  await page.waitForFunction(() => document.querySelector("video")?.currentTime > 0.5);
  await page.getByLabel("解析器播放线路", { exact:true }).selectOption("resolver-backup");
  await page.waitForFunction(() => document.querySelector('[aria-label="解析器播放线路"]')?.value === "resolver-backup" && !document.querySelector('[aria-label="解析器播放线路"]').disabled);
  await page.waitForFunction(() => document.querySelector("video")?.currentTime > 0.5);
  assert.equal(await page.getByLabel("源播放线路", { exact:true }).inputValue(), "source-backup");
  await page.getByRole("button", { name:"刷新", exact:true }).click();
  await page.waitForFunction(() => document.querySelector("video")?.currentTime > 0.5);
  assert.equal(await page.getByLabel("解析器播放线路", { exact:true }).inputValue(), "resolver-backup");
  const selectedServers = await page.evaluate(() => JSON.parse(localStorage.getItem("hpp.playback.servers")));
  assert.equal(selectedServers[JSON.stringify(["source","fixture.local"])], "source-backup");
  assert.equal(selectedServers[JSON.stringify(["resolver","fixture.selection-resolver"])], "resolver-backup");
  await page.screenshot({path:join(output,"resolver-playback-options.png")});
  const fallbackRequestStart = upstream.length;
  await chooseEpisode(page, "备用流测试");
  await page.waitForFunction(() => {
    const streams = document.querySelector('[aria-label="源播放流"]');
    return streams?.value === "1" && !streams.disabled && document.querySelector("video")?.currentTime > 0.5;
  });
  assert(upstream.slice(fallbackRequestStart).some(request => request.url === "/unavailable.mpd"));
  report.passed.push("An unavailable DASH manifest falls back to MP4 while keeping the source stream selector available");
  report.passed.push("Source and resolver server controls use separate IDs, resolver candidate streams play, and refresh retains both stages' selections");
  await page.getByRole("button",{name:"关闭面板"}).click();
  await page.getByRole("button", { name: "返回", exact: true }).click();
  assert((await dispatch({ action:"remove", params:{id:"fixture.selection-resolver"} })).ok);
  await page.evaluate(() => window.dispatchEvent(new Event("hpp.changed")));
  await page.getByRole("textbox", { name: "搜索所有插件" }).fill("fail"); await page.locator(".hpp-search").getByRole("button", { name: "搜索", exact: true }).click(); await page.getByText("搜索失败", { exact: true }).waitFor(); assert.equal(await page.getByRole("alert").count(), 0);
  await openPluginCenter(page);
  const sourceSwitch = checked => page.getByRole("switch", { name: /^启用 /, checked });
  await sourceSwitch(true).click();
  await sourceSwitch(false).click();
  await sourceSwitch(true).waitFor();
  await page.reload(); await openPluginCenter(page); await sourceSwitch(true).waitFor();
  await page.getByRole("button", { name: "返回", exact: true }).click();
  const preference = await page.evaluate(() => JSON.parse(localStorage.getItem("hpp.playback.servers"))[JSON.stringify(["source", "fixture.local"])]);
  assert.equal(preference, "source-backup");
  report.passed.push("Source streams and playback servers can be selected while preserving the current position, and stage-scoped server choices persist across episodes and reload");
  const mock = await page.evaluate(async () => {
    const { createMockHost } = await import("/src/plugins/mockHost.ts");
    let clock = 1000; const first = createMockHost({ now: () => clock }), second = createMockHost();
    const original = new Uint8Array([0, 255]); await first.hg.storage.set("bytes", original); original[0] = 99;
    await first.hg.storage.set("ttl", true, { ttlSec: 1 }); clock += 1001;
    return { bytes: Array.from(await first.hg.storage.get("bytes")), expired: await first.hg.storage.get("ttl") === undefined, isolated: await second.hg.storage.get("bytes") === undefined };
  });
  assert.deepEqual(mock, { bytes: [0, 255], expired: true, isolated: true });
  report.passed.push("Authoring mock preserves binary value semantics, TTL and host-instance isolation");
  report.passed.push("Playback refresh, readable plugin errors, disable/re-enable and reload persistence");
  // Exercise the production navigation and the new host-owned library.
  const rail = page.getByRole("navigation", { name: "主导航" });
  assert.equal(await rail.getByRole("button", { name: "排行榜", exact: true }).count(), 0);
  assert.equal(await rail.getByRole("button", { name: "登录 FreeTV", exact: true }).count(), 0);
  await selectCategorySource(page,"本地虚构影院");
  assert.equal(await page.getByRole("button", { name: "推荐分区 · 本地虚构影院", exact: true }).count(), 0);
  await page.getByRole("button", { name: /分类中的虚构短剧/ }).click();
  await chooseEpisode(page, '普通视频');
  await page.waitForFunction(() => document.querySelector('video')?.currentTime > 0.5);
  await page.getByRole("button",{name:"关闭面板"}).click();
  await page.locator(".desktop-control-row").getByRole("button", { name: "本地收藏", exact: true }).click();
  await page.locator(".desktop-control-row").getByRole("button", { name: "取消本地收藏", exact: true }).waitFor();
  await playerPanel(page, "详情"); await page.getByRole("button", { name: "追更这部作品", exact: true }).click();
  await chooseEpisode(page, '普通视频');
  await page.waitForFunction(() => document.querySelector("video")?.currentTime > 0.5);
  await page.evaluate(() => { const video = document.querySelector("video"); video.currentTime = 2; video.pause(); });
  await page.waitForFunction(() => document.querySelector("video")?.paused);
  await page.getByRole("button",{name:"关闭面板"}).click();
  await page.getByRole("button",{name:"返回",exact:true}).click();
  await rail.getByRole("button", { name: "我的", exact: true }).click();
  await page.locator(".hpp-local-library").getByRole("heading", { name: "重命名虚构影院", exact: true }).waitFor();
  await page.getByRole("navigation",{name:"片库分栏"}).getByRole("button", { name: /^历史/ }).click();
  await page.locator(".hpp-local-entry").filter({has:page.getByRole("heading",{name:"重命名虚构影院"})}).getByRole("button", { name: "继续观看", exact: true }).click();
  await chooseEpisode(page, '普通视频');
  await page.waitForFunction(() => document.querySelector("video")?.currentTime >= 2);
  const libraryData = JSON.parse(await readFile(join(data, "library.json"), "utf8"));
  assert(Object.values(libraryData.progress).some(p => p.pluginId === "fixture.local" && p.playlistId === "main" && p.episodeId === "progressive" && p.positionSec >= 2));
  assert(Object.values(libraryData.entries).some(e => e.favorite && e.tracking));
  await page.getByRole("button",{name:"关闭面板"}).click();
  await page.getByRole("button",{name:"返回",exact:true}).click();
  await rail.getByRole("button", { name: "分类", exact: true }).click();
  await page.getByRole("button", { name: /分类中的虚构短剧/ }).waitFor();
  await page.getByRole("button", { name: "年份：不限", exact: true }).click();
  await page.getByRole("dialog", { name: "年份", exact: true }).getByRole("button", { name: "2026", exact: true }).click();
  await page.getByRole("button", { name: /筛选后的虚构短剧/ }).waitFor();
  await page.getByLabel("分类排序", { exact: true }).selectOption("latest");
  await page.getByText("最新", { exact: true }).last().waitFor();
  await page.screenshot({ path: join(output, "plugin-category.png") });
  const searchRules = await page.evaluate(async () => {
    const { SearchIndex } = await import("/src/plugins/searchModel.ts");
    const { alignedEpisode } = await import("/src/plugins/PluginMediaDetail.tsx");
    const hit = (pluginId, title, year, type) => ({ pluginId, item: { id: "one", title, year, type } });
    return {
      compatible: new SearchIndex().append([hit("a", "Ａ，B", 2026, "movie"), hit("b", "a b", 2026, "movie")]).length,
      conflict: new SearchIndex().append([hit("a", "AB", 2026, "movie"), hit("b", "AB", 2025, "movie")]).length,
      typeConflict: new SearchIndex().append([hit("a", "AB", 2026, "other"), hit("b", "AB", 2026, "movie")]).length,
      symbolConflict: new SearchIndex().append([hit("a", "A+B"), hit("b", "AB")]).length,
      identity: alignedEpisode({ id: "old", index: 1, season: 2, episodeNumber: 1 }, [{ id: "wrong", index: 1, season: 1, episodeNumber: 1 }, { id: "right", index: 9, season: 2, episodeNumber: 1 }])?.id,
      ambiguous: alignedEpisode({ id: "old", index: 1, episodeNumber: 1 }, [{ id: "a", index: 1, episodeNumber: 1 }, { id: "b", index: 2, episodeNumber: 1 }]) === undefined,
      indexOnly: alignedEpisode({ id: "old", index: 1 }, [{ id: "new", index: 1 }]) === undefined,
    };
  });
  assert.deepEqual(searchRules, { compatible: 1, conflict: 2, typeConflict: 2, symbolConflict: 2, identity: "right", ambiguous: true, indexOnly: true });
  report.passed.push("Plugin home and category navigation, filters/sort, local favorites and tracking, actual episode-ID resume, title/year/type merging, unambiguous season/episode alignment and removal of legacy account/rank entries");
  const echo = `export const meta={id:"fixture.echo",name:"另一个虚构来源",version:"1.0.0",protocol:1};export default ()=>({media:{getDetail(){return {id:"echo",title:"合成影像 · FreeTV",playlists:[{id:"p",episodes:[]}]};},resolvePlayback(){}},search:{search({query}){return {items:[{id:"echo",title:"合成影像 · FreeTV",type:"short"}],next:null};}}});`;
  assert((await dispatch({action:"import",params:{code:echo}})).ok);
  await page.reload();
  await rail.getByRole("button", { name: "搜索", exact: true }).click();
  await page.getByRole("textbox", { name: "搜索所有插件" }).fill("多来源");
  await page.locator(".hpp-search").getByRole("button", { name: "搜索", exact: true }).click();
  await page.getByRole("button", { name: /合成影像.*2 个来源/ }).waitFor();
  await page.getByRole("button", { name: /合成影像.*2 个来源/ }).click();
  await page.getByRole("heading", { name: "选择内容来源", exact: true }).waitFor();
  assert.equal(await page.locator(".hpp-source-choice").getByRole("button").count(),3);
  await page.locator(".hpp-source-choice").getByRole("button", { name: "关闭", exact: true }).click();
  await page.getByRole("textbox", { name: "搜索所有插件" }).fill("fail");
  await page.locator(".hpp-search").getByRole("button", { name: "搜索", exact: true }).click();
  await page.locator(".legacy-search-poster").filter({hasText:"合成影像"}).waitFor();
  await page.getByText("已搜索 2/2 个来源", { exact: true }).waitFor();
  assert.equal(await page.getByRole("alert").count(), 0);
  await dispatch({action:"remove",params:{id:"fixture.echo"}});
  report.passed.push("Two-source aggregate search merges matching titles, requires explicit provider choice and keeps successful results when another provider fails");
  await openPluginCenter(page);
  // Exercise production host-rendered forms, including every protocol field type.
  const formCode = (await readFile(join(root, "src-tauri/crates/hpp/tests/fixtures/forms.js"), "utf8")).replaceAll("__FIXTURE_BASE__", base);
  await importTab(page, "FreeTV 插件");
  await pasteSource(page, formCode);
  await installedTab(page);
  const formCard = page.locator("article.hpp-plugin").filter({ has: page.getByRole("heading", { name: "虚构账号与表单" }) });
  const formPlugin = page.locator(".refined-plugin-detail");
  await formCard.waitFor();
  await formCard.getByRole("button", { name: /设置与日志/ }).click();
  await formPlugin.getByRole("button", { name: "设置虚构别名", exact: true }).click();
  await formPlugin.getByLabel("别名", { exact: true }).fill("未登录时输入");
  await formPlugin.getByRole("button", { name: "提交", exact: true }).click();
  await formPlugin.getByRole("alert").filter({ hasText: "请先登录虚构账号" }).waitFor();
  assert.equal(await formPlugin.getByLabel("别名", { exact: true }).inputValue(), "未登录时输入");
  await formPlugin.getByRole("button", { name: "取消", exact: true }).click();
  await formPlugin.getByRole("button", { name: "虚构账号登录", exact: true }).click();
  assert(await formPlugin.getByRole("button", { name: "提交", exact: true }).isDisabled());
  await formPlugin.getByLabel("账号", { exact: true }).fill("viewer");
  await formPlugin.getByLabel("密码", { exact: true }).fill("wrong");
  await formPlugin.getByRole("button", { name: "提交", exact: true }).click();
  await formPlugin.getByRole("alert").filter({ hasText: "虚构凭据不正确" }).waitFor();
  assert.equal(await formPlugin.getByLabel("账号", { exact: true }).inputValue(), "viewer");
  await formPlugin.getByLabel("密码", { exact: true }).fill("synthetic-password");
  await formPlugin.getByRole("button", { name: "提交", exact: true }).click();
  await formPlugin.getByRole("heading", { name: "完成虚构验证" }).waitFor();
  await page.waitForFunction(() => document.querySelector(".hpp-captcha")?.naturalWidth > 0);
  assert(await formPlugin.getByRole("button", { name: "完成登录", exact: true }).isDisabled());
  await formPlugin.getByLabel("邮箱", { exact: true }).fill("viewer@example.com");
  await formPlugin.getByLabel("验证数字", { exact: true }).fill("12.5");
  await formPlugin.getByLabel("区域", { exact: true }).selectOption("local");
  await formPlugin.getByLabel("短信码", { exact: true }).fill("123456");
  await formPlugin.getByLabel("图形验证码", { exact: true }).fill("FreeTV");
  await page.screenshot({ path: join(output, "forms-multistep.png") });
  await formPlugin.getByRole("button", { name: "完成登录", exact: true }).click();
  await formPlugin.getByText("虚构观众", { exact: true }).waitFor();
  assert.equal(await formPlugin.locator("input[type=password]").count(), 0);
  await page.waitForFunction(() => document.querySelector(".hpp-profile img")?.naturalWidth > 0);
  await formPlugin.getByRole("button", { name: "注册账号", exact: true }).click();
  assert.deepEqual(await page.evaluate(() => window.__HPP_TEST_OPENED_URLS__), ["https://accounts.example/register"]);
  await formPlugin.getByRole("button", { name: "设置虚构别名", exact: true }).click();
  await formPlugin.getByLabel("别名", { exact: true }).fill("新观众");
  await formPlugin.getByRole("button", { name: "提交", exact: true }).click();
  await formPlugin.getByRole("heading", { name: "确认虚构别名", exact: true }).waitFor();
  await formPlugin.getByRole("button", { name: "提交", exact: true }).click();
  await formPlugin.getByRole("status").filter({ hasText: "虚构别名已保存：新观众" }).waitFor();
  await page.screenshot({ path: join(output, "forms-account.png") });
  report.passed.push("Auth/UI discovery, AUTH_REQUIRED, AUTH_INVALID with preserved inputs, eight field types, merged multi-step values, hidden challenge rotation, proxied captcha/avatar and external registration command");
  // Both account session and actions survive a page reload; raw credentials do not.
  await page.reload();
  await openPluginCenter(page);
  await formCard.getByRole("button", { name: /设置与日志/ }).click();
  await formPlugin.getByText("虚构观众", { exact: true }).waitFor();
  const formStorage = await readFile(join(data, "fixture.forms", "storage.json"), "utf8");
  assert(!formStorage.includes("synthetic-password"));
  assert(!await page.evaluate(() => Object.values(localStorage).some(value => value.includes("synthetic-password"))));
  await formPlugin.getByRole("button", { name: "模拟登录失效", exact: true }).click();
  await formPlugin.getByRole("button", { name: "提交", exact: true }).click();
  await formPlugin.getByRole("alert").filter({ hasText: "登录已失效，请重新登录" }).waitFor();
  assert.equal(await formPlugin.getByText("虚构观众", { exact: true }).count(), 0);
  await formPlugin.getByRole("button", { name: "取消", exact: true }).click();
  await formPlugin.getByRole("button", { name: "直接登录虚构账号", exact: true }).click();
  await formPlugin.getByText("虚构观众", { exact: true }).waitFor();
  await formPlugin.getByRole("button", { name: "模拟退出接口失败", exact: true }).click();
  await formPlugin.getByRole("button", { name: "提交", exact: true }).click();
  await formPlugin.getByRole("status").filter({ hasText: "已启用虚构退出失败" }).waitFor();
  await formPlugin.getByRole("button", { name: "退出登录", exact: true }).click();
  await formPlugin.getByRole("alert").filter({ hasText: "虚构退出接口暂不可用" }).waitFor();
  await formPlugin.getByRole("button", { name: "虚构账号登录", exact: true }).waitFor();
  assert.equal(await formPlugin.getByText("虚构观众", { exact: true }).count(), 0);
  // Closing the plugin panel cancels even a submit that omitted ctx.signal.
  await formPlugin.getByRole("button", { name: "等待中的操作", exact: true }).click();
  await formPlugin.getByRole("button", { name: "提交", exact: true }).click();
  await formPlugin.getByRole("button", { name: "提交中…", exact: true }).waitFor();
  await page.getByRole("button", { name: "返回", exact: true }).click();
  await page.getByRole("button", { name: "搜索", exact: true }).first().click();
  await new Promise(resolve => setTimeout(resolve, 5200));
  assert(!(await readFile(join(data, "fixture.forms", "storage.json"), "utf8")).includes("cancelled-operation"));
  report.passed.push("Persisted plugin-owned login, credentials absent from host storage, AUTH_EXPIRED clears account UI, form-less auth, upstream logout failure still clears local session, and leaving the panel cancels submit");
  const resolverCode = `
    export const meta = {id:"fixture.account-resolver",name:"虚构账号解析器",kind:"resolver",matches:["*"],version:"1.0.0",protocol:1};
    export default hg => ({
      resolver:{resolve(){throw new hg.PluginError("AUTH_EXPIRED","解析器账号已失效",{details:{pluginId:"fixture.forms"}});}},
      auth:{getMethods(){return {methods:[{id:"direct",label:"解析器虚构登录"}]};},submit(){return {status:"ok",user:{id:"resolver-user",name:"虚构解析器用户"}};},getProfile(){return null;},logout(){}}
    });`;
  await openPluginCenter(page);
  await importTab(page, "FreeTV 插件");
  await pasteSource(page, resolverCode);
  await installedTab(page);
  const resolverPlugin = page.locator("article.hpp-plugin").filter({ has: page.getByRole("heading", { name: "虚构账号解析器" }) });
  await resolverPlugin.getByText("已就绪", { exact: true }).waitFor({ state: "attached" });
  const updatedSource = await dispatch({ action: "import", params: { code: formCode.replace('format: "progressive"', 'kind: "page"') } });
  assert(updatedSource.ok);
  await page.getByRole("button", { name: "返回", exact: true }).click();
  await page.getByRole("button", { name: "搜索", exact: true }).first().click();
  const resolverFailure = await page.evaluate(async () => {
    const { pluginCommand } = await import("/src/plugins/client.ts");
    try { await pluginCommand("media.prepare", { id: "fixture.forms", resolverId: "fixture.account-resolver", requestId: "browser-resolver-auth", args: { mediaId: "one", episodeId: "one", reason: "play", codecs: ["h264"] } }); }
    catch (e) { return { code: e.code, pluginId: e.pluginId }; }
  });
  assert.deepEqual(resolverFailure, { code: "AUTH_EXPIRED", pluginId: "fixture.account-resolver" });
  await page.getByRole("button", { name: "去登录", exact: true }).click();
  await page.locator(".refined-plugin-detail").getByRole("button", { name: "解析器虚构登录", exact: true }).click();
  await page.locator(".refined-plugin-detail").getByText("虚构解析器用户", { exact: true }).waitFor();
  await page.getByRole("button", { name: "返回", exact: true }).click();
  await page.getByRole("button", { name: "搜索", exact: true }).first().click();
  assert.equal(await page.getByRole("button", { name: "去登录", exact: true }).count(), 0);
  report.passed.push("Chained resolver auth failure uses host-owned provider identity, ignores spoofed details, opens the resolver login panel and clears the login prompt after success");
  assert((await dispatch({action:"import",params:{code:formCode}})).ok);
  assert((await dispatch({action:"call",params:{id:"fixture.forms",method:"auth.submit",args:{methodId:"direct",values:{}},requestId:"cloud-login"}})).ok);
  const cloud = await dispatch({action:"call",params:{id:"fixture.forms",method:"library.listMedia",args:{kind:"favorites"},requestId:"cloud-library"}});
  assert(cloud.ok);
  assert.equal(cloud.value.items[0].title,"云端虚构收藏");
  const item = { ...cloud.value.items[0], episodeCount:6 };
  assert((await dispatch({action:"library.put",params:{pluginId:"fixture.forms",item,favorite:true}})).ok);
  assert((await dispatch({action:"library.tracking.sync",params:{pluginId:"fixture.forms",item,playlistId:"main",enable:true,
    episodes:Array.from({length:6},(_,index)=>({id:`ep:${index+1}`,index:index+1,label:`第 ${index+1} 集`})),
  }})).ok);
  await page.reload();
  await rail.getByRole("button", { name: "我的", exact: true }).click();
  assert.equal(await page.getByRole("button", { name: "来自片源", exact: true }).count(), 0);
  await page.getByRole("button",{name:"检查追更",exact:true}).click();
  await page.getByText("更新至第 7 集", {exact:true}).waitFor();
  const afterUpdates=await dispatch({action:"library.list",params:{}});
  assert(afterUpdates.ok);assert(!afterUpdates.value.some(e=>e.mediaId==="not-requested"));
  const imported=afterUpdates.value.find(e=>e.pluginId==="fixture.forms"&&e.mediaId==="cloud-one");
  assert(imported.favorite&&imported.tracking&&imported.item.episodeCount===7);
  await page.screenshot({path:join(output,"plugin-library.png")});
  await dispatch({action:"remove",params:{id:"fixture.forms"}});
  await page.reload();
  await rail.getByRole("button",{name:"我的",exact:true}).click();
  const unavailable=page.locator(".hpp-local-library .hpp-local-entry").filter({has:page.getByRole("heading",{name:"云端虚构收藏",exact:true})});
  await unavailable.getByText(/来源不可用/).waitFor();assert(await unavailable.getByRole("button",{name:"查看作品",exact:true}).isDisabled());
  report.passed.push("Account libraries remain callable through the host, while favorites mark new episodes from confirmed playlists and retain unavailable sources");
  await testPluginSocial({ page, dispatch, root, base, output, report, rail });
  await testPluginExtraContent({ page, dispatch, root, base, output, report, rail });
  await testPluginFeed({ page, dispatch, root, base, output, report, rail });
  await testPluginSourceSwitch({ page, dispatch, root, base, output, report, rail });
  for (const p of (await dispatch({ action: "list", params: {} })).value || []) {
    if (p.meta.id.startsWith("fixture.")) await dispatch({ action: "remove", params: { id: p.meta.id } });
  }
  await testPluginBrowsing({ page, dispatch, root, base, output, report, rail });
  await testResolverPreferences({ page, dispatch, root, base, output, report, rail });
  // Distribution UI uses real host downloads, including extensionless redirected lists.
  const distributionCode = (version, broken = false) => `export const meta={id:"fixture.distributed",name:"分发虚构影院",version:"${version}",protocol:1};export default () => ${broken ? '{throw new Error("测试初始化失败")}' : '({media:{getDetail(){return {id:"one",title:"分发测试",playlists:[{id:"main",episodes:[]}]};},resolvePlayback(){return {streams:[{url:"https://media.example/fixture.mp4",format:"progressive"}]};}}})'};`;
  const importDir = join(data, ".imports"); await mkdir(importDir);
  await writeFile(join(importDir, "source.js"), distributionCode("1.0.0"));
  await writeFile(join(importDir, "manifest.json"), JSON.stringify({ name: "本地插件集", plugins: [{ id:"fixture.distributed", name:"分发虚构影院", description:"虚构源列表简介", version:"1.0.0", url:"source.js" }] }));
  await openPluginCenter(page);
  await page.evaluate(paths => { window.__HPP_TEST_FILE_PATHS__ = paths; }, [join(importDir, "manifest.json")]);
  await importTab(page, "FreeTV 插件");
  await page.getByRole("button", { name: "读取文件", exact: true }).click();
  await page.getByRole("heading", { name: "本地插件集", exact: true }).waitFor();
  await page.getByLabel("读取预览").getByText("虚构源列表简介", { exact: true }).waitFor();
  await page.getByRole("checkbox", { name: "仅安装，暂不启用", exact: true }).check();
  await page.getByRole("button", { name: "导入所选（1）", exact: true }).click();
  const distributed = page.locator("article.hpp-plugin").filter({ has: page.getByRole("heading", { name: /^分发虚构影院/ }) });
  await installedTab(page);
  await page.getByRole("searchbox", { name: "查找来源或订阅", exact: true }).fill("分发虚构影院");
  await distributed.getByText("禁用", { exact: true }).waitFor({ state: "attached" });
  await distributed.getByRole("button", { name: /设置与日志/ }).click();
  await page.locator(".plugin-overview").getByText("本地插件集", { exact: true }).waitFor();
  await importTab(page, "FreeTV 插件");
  const remoteList = version => JSON.stringify({ name:"远程插件集", plugins:[
    {id:"fixture.distributed",name:"分发虚构影院",version,url:"source"},
    {id:"fixture.wrong",name:"身份不一致",version,url:"source"},
    {id:"fixture.unselected",name:"不下载条目",version,url:"missing"}
  ] });
  distributionFiles.set("/distribution/set/list", remoteList("1.0.0")); distributionFiles.set("/distribution/set/source", distributionCode("1.0.0"));
  await page.getByRole("textbox", { name: "来源地址", exact: true }).fill(`${base}/distribution/start`);
  await page.getByRole("button", { name: "读取", exact: true }).click();
  await page.getByRole("heading", { name: "远程插件集", exact: true }).waitFor();
  await page.getByRole("button", { name: "订阅 · 远程插件集", exact: true }).click();
  await page.getByRole("button", { name: "刷新订阅 · 远程插件集", exact: true }).waitFor();
  await page.getByRole("checkbox", { name: "仅安装，暂不启用", exact: true }).uncheck();
  await page.getByRole("button", { name: "导入所选（3）", exact: true }).waitFor();
  assert.equal(distributionRequests.some(r => r.path.endsWith("/source")), false);
  await page.getByRole("checkbox", { name: "选择 不下载条目", exact: true }).uncheck();
  await page.getByRole("button", { name: "导入所选（2）", exact: true }).click();
  await page.getByLabel("插件导入结果").getByText(/文件的 id 或 version 与列表不一致/).waitFor();
  await installedTab(page);
  await distributed.getByText("启用", { exact: true }).waitFor({ state: "attached" });
  assert.equal(distributionRequests.some(r => r.path.endsWith("/missing")), false);
  distributionFiles.set("/distribution/set/list", remoteList("1.1.0")); distributionFiles.set("/distribution/set/source", distributionCode("1.1.0", true));
  await importTab(page);
  await page.getByRole("button", { name: "检查更新", exact: true }).click();
  await page.getByRole("button", { name: "更新所选（1）", exact: true }).waitFor();
  await installedTab(page);
  await distributed.getByText("v1.0.0 · 内容源", { exact: true }).waitFor();
  await importTab(page);
  await page.getByRole("button", { name: "更新所选（1）", exact: true }).click();
  await installedTab(page);
  await distributed.getByText("运行失败", { exact: true }).waitFor({ state: "attached" });
  await distributed.getByRole("button", { name: /设置与日志/ }).click();
  await page.locator(".refined-plugin-detail").getByRole("button", { name: "恢复旧版", exact: true }).click();
  await installedTab(page);
  await distributed.getByText("启用", { exact: true }).waitFor({ state: "attached" });
  await distributed.getByText("v1.0.0 · 内容源", { exact: true }).waitFor();
  distributionFiles.set("/distribution/set/list", remoteList("1.2.0")); distributionFiles.set("/distribution/set/source", distributionCode("1.2.0"));
  await importTab(page);
  await page.getByRole("button", { name: "检查更新", exact: true }).click();
  await page.getByRole("button", { name: "更新所选（1）", exact: true }).click();
  await installedTab(page);
  await distributed.getByText("v1.2.0 · 内容源", { exact: true }).waitFor();
  await installedTab(page);
  await distributed.getByText("启用", { exact: true }).waitFor({ state: "attached" });
  await page.getByRole("button", { name: "返回", exact: true }).click();
  await openSettings(page);
  for (const name of ["启动时自动检查插件更新", "自动安装插件更新"]) {
    const toggle = page.getByRole("button", { name, exact: true });
    if (await toggle.getAttribute('aria-pressed') !== 'true') await toggle.click();
    await page.waitForFunction(label => [...document.querySelectorAll('button[aria-pressed]')].some(e => e.getAttribute('aria-label') === label && e.getAttribute('aria-pressed') === 'true' && !e.disabled), name);
  }
  await page.getByRole("button", { name: "插件中心", exact: true }).click();
  await importTab(page);
  const removeSubscription = page.getByRole("button", { name: "取消订阅 · 远程插件集", exact: true });
  await removeSubscription.click();
  await removeSubscription.waitFor({ state: "detached" });
  distributionFiles.set("/distribution/set/tvbox-config", JSON.stringify({ name: "TVBox 夹具", sites: [{ key: "vod", name: "测试点播源", type: 1, api: "./vod" }] }));
  const importAddress = page.getByRole("textbox", { name: "来源地址", exact: true });
  await importAddress.fill(`${base}/distribution/set/tvbox-config`);
  const readImport = page.getByRole("button", { name: "读取", exact: true });
  const kind = page.getByRole("combobox", { name: "来源类型", exact: true });
  await kind.selectOption("hpp");
  await readImport.click();
  const importPreview = page.getByLabel("读取预览");
  await importPreview.getByText(/需要 plugins 数组/).waitFor();
  await kind.selectOption("auto");
  await importPreview.waitFor({ state: "detached" });
  assert.equal(await importAddress.inputValue(), `${base}/distribution/set/tvbox-config`);
  await readImport.click();
  await importPreview.getByRole("checkbox", { name: "选择 测试点播源", exact: true }).waitFor();
  await page.getByRole("button", { name: "订阅 · TVBox 夹具", exact: true }).click();
  const refreshSubscription = page.getByRole("button", { name: "刷新订阅 · TVBox 夹具", exact: true });
  await refreshSubscription.waitFor();
  await kind.selectOption("hpp");
  await refreshSubscription.click();
  await importPreview.getByRole("checkbox", { name: "选择 测试点播源", exact: true }).waitFor();
  report.passed.push("Automatic import detects the document, mode changes clear stale previews, and subscriptions refresh using the saved kind");
  await page.screenshot({ path: join(output, "plugin-distribution.png") });
  assert(distributionRequests.every(r => !r.headers.cookie && !r.headers.authorization && !r.headers["x-fixture-token"]));
  report.passed.push("Native-file selection transport, local relative manifest, install-only, redirected extensionless remote manifest, selected-only downloads, identity mismatch isolation, update preview without replacement, failed-update restoration and selected higher-version installation");
  }
  assert.deepEqual(errors, []); assert.deepEqual(report.external, []); assert(upstream.every(r => r.url === "/" || r.publicFixture || r.token === "local-fixture"));
  await writeFile(join(output, "upstream.json"), JSON.stringify(upstream, null, 2));
} catch (e) {
  report.error = String(e.stack || e); process.exitCode = 1; console.error(report.error); await page?.screenshot({ path: join(output, "failure.png") }).catch(() => {});
} finally {
  await writeFile(join(output, "report.json"), JSON.stringify(report, null, 2)); await browser?.close(); await vite?.close(); server?.closeAllConnections(); await new Promise(resolve => server ? server.close(resolve) : resolve()); host?.kill();
  assert(resolve(data).startsWith(resolve(tmpdir()) + sep) && basename(data).startsWith("hghub-hpp-"), "Refuse cleanup outside the generated fixture directory");
  await rm(data, { recursive: true, force: true }); console.log(JSON.stringify(report, null, 2)); console.log(`Artifacts: ${output}`);
}


function resolveBrowserExecutable() {
  if (process.env.BROWSER_EXECUTABLE) return process.env.BROWSER_EXECUTABLE;
  if (process.platform !== "win32") return undefined;
  const candidates = [
    "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
    "C:/Program Files/Microsoft/Edge/Application/msedge.exe",
    "C:/Program Files/Google/Chrome/Application/chrome.exe",
    "C:/Program Files (x86)/Google/Chrome/Application/chrome.exe",
    process.env.LOCALAPPDATA ? join(process.env.LOCALAPPDATA, "Google/Chrome/Application/chrome.exe") : "",
  ].filter(Boolean);
  return candidates.find(candidate => existsSync(candidate));
}

function videoTorrent(clip, webseed) {
  const joined = Buffer.concat([clip, clip]);
  const pieceLength = 16384;
  const pieces = Buffer.concat(Array.from({ length: Math.ceil(joined.length / pieceLength) }, (_, index) => {
    return createHash("sha1").update(joined.subarray(index * pieceLength, (index + 1) * pieceLength)).digest();
  }));
  const files = ["first.mp4", "second.mp4"].map(name => ({ length: clip.length, path: [name] }));
  return bencode({ info: { files, name: "fixture", "piece length": pieceLength, pieces }, "url-list": [webseed] });
}

function bencode(value) {
  if (typeof value === "number") return Buffer.from(`i${value}e`);
  if (typeof value === "string" || Buffer.isBuffer(value)) {
    const bytes = Buffer.from(value);
    return Buffer.concat([Buffer.from(`${bytes.length}:`), bytes]);
  }
  if (Array.isArray(value)) return Buffer.concat([Buffer.from("l"), ...value.map(bencode), Buffer.from("e")]);
  return Buffer.concat([
    Buffer.from("d"),
    ...Object.keys(value).sort().flatMap(key => [bencode(key), bencode(value[key])]),
    Buffer.from("e"),
  ]);
}


function toneWav(seconds) {
  const sampleRate = 16000;
  const sampleCount = seconds * sampleRate;
  const wave = Buffer.alloc(44 + sampleCount * 2);
  wave.write("RIFF", 0);
  wave.writeUInt32LE(wave.length - 8, 4);
  wave.write("WAVEfmt ", 8);
  wave.writeUInt32LE(16, 16);
  wave.writeUInt16LE(1, 20);
  wave.writeUInt16LE(1, 22);
  wave.writeUInt32LE(sampleRate, 24);
  wave.writeUInt32LE(sampleRate * 2, 28);
  wave.writeUInt16LE(2, 32);
  wave.writeUInt16LE(16, 34);
  wave.write("data", 36);
  wave.writeUInt32LE(sampleCount * 2, 40);
  for (let sample = 0; sample < sampleCount; sample++) {
    wave.writeInt16LE(Math.round(2500 * Math.sin(2 * Math.PI * 440 * sample / sampleRate)), 44 + sample * 2);
  }
  return wave;
}
