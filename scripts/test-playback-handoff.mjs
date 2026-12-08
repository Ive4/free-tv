import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { join } from "node:path";

const androidAgent = "Mozilla/5.0 (Linux; Android 13) AppleWebKit/537.36 Chrome/130.0.0.0 Safari/537.36";
const target = { pluginId: "fixture.local", mediaId: "one", playlistId: "main",
  episodeId: "progressive", positionSec: 2 };

export async function testTvPlaybackHandoff({ browser, connectPage, dispatch, base, ui, root, report, torrentReads }) {
  const pagedTarget = { ...target, episodeId: "paged-actual" };
  const code = (await readFile(join(root, "tests/fixtures/plugin-local.js"), "utf8"))
    .replaceAll("__FIXTURE_BASE__", base)
    .replace('    media:{', '    media:{listEpisodes(){return {items:[{id:"paged-actual",index:5},{id:"locked",index:6,locked:true}],next:"next"}} ,')
    .replace('label:"备用流测试"}]}]};},', 'label:"备用流测试"}],next:"next"}]};},');
  assert((await dispatch({ action: "import", params: { code } })).ok);
  const torrentSource = `
    export const meta = {id:"fixture.handoff-bt",name:"BT 接力源",version:"1.0.0",protocol:1,allowInsecureHttp:true};
    export default () => ({media:{
      getDetail() { return {id:"one",title:"BT 接力夹具",playlists:[{id:"main",episodes:[{id:"bt",index:1}]}]}; },
      resolvePlayback() { return {streams:[{kind:"torrent",url:${JSON.stringify(base + "/distribution/handoff.torrent")}}]}; },
    }});
  `;
  assert((await dispatch({ action: "import", params: { code: torrentSource } })).ok);
  assert((await dispatch({ action: "proxy.plugin.set", params: { id: "fixture.handoff-bt", mode: "direct" } })).ok);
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
        return id;
      },
      action(action) {
        pending = { ticket:"remote-action", requestId:++id, action };
      },
      confirm() { this.action({kind:"confirm"}); },
    };
    bridge.invoke = async (name, args) => {
      if (name === "tv_remote_start") return null;
      if (name === "tv_remote_finish") { window.handoffFixture.finished = args; return null; }
      if (name === "tv_remote_poll") {
        window.handoffFixture.ready = args.handoffReady;
        const item = pending;
        pending = null;
        return { connection, pending:item, phones:[], approval:null, playbackId:null, activeHandoff:active };
      }
      if (name === "tv_remote_handoff_update") {
        window.handoffFixture.events.push(args.event.kind);
        window.handoffFixture.last = args;
        if (args.event.kind === "playing") {
          window.handoffFixture.playingPosition = document.querySelector("[data-route-surface=true] video")?.currentTime;
        }
        if (["playing","cancel","fail"].includes(args.event.kind)) active = null;
        return true;
      }
      if (name === "hpp_manage" && args.action === "call" && args.params.method === "media.getDetail"
          && window.handoffFixture.holdDetail) {
        window.handoffFixture.holdDetail = false;
        await new Promise(resolve => { window.handoffFixture.releaseDetail = resolve; });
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
  await tv.waitForFunction(() => window.handoffFixture.finished?.ticket === "remote-action");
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
  await tv.evaluate(() => {
    const original = HTMLMediaElement.prototype.play;
    window.handoffFixture.restorePlay = () => { HTMLMediaElement.prototype.play = original; };
    HTMLMediaElement.prototype.play = function () {
      window.handoffFixture.blockedStart = true;
      return Promise.resolve();
    };
  });
  await tv.evaluate(target => window.handoffFixture.send(target), target);
  await prompt.getByRole("button", {name:"继续播放",exact:true}).click();
  await tv.waitForFunction(() => window.handoffFixture.blockedStart);
  await tv.evaluate(() => window.handoffFixture.restorePlay());
  await tv.locator("[data-route-surface=true]").getByRole("button", {name:"下一集",exact:true}).click();
  await tv.waitForFunction(() => ["playing","cancel"].includes(window.handoffFixture.last.event.kind));
  assert.equal(await tv.evaluate(() => window.handoffFixture.last.event.kind), "cancel",
    "a different episode must cancel the accepted handoff");
  await tv.waitForFunction(() => {
    const video = document.querySelector("[data-route-surface=true] video");
    return video && !video.paused;
  });
  await tv.evaluate(() => window.handoffFixture.action({kind:"prepareImport",locations:["https://fixture.invalid/source.js"],public:true}));
  await tv.getByRole("textbox", {name:"来源地址"}).waitFor({timeout:7000});
  await tv.evaluate(target => window.handoffFixture.send(target), target);
  await tv.waitForFunction(() => ["fail","start"].includes(window.handoffFixture.last.event.kind));
  assert.equal(await tv.evaluate(() => window.handoffFixture.last.event.reason), "busy",
    "a phone request must leave television plugin import in place");
  const resume = tv.getByRole("button", { name:"继续观看 · 本地虚构影院",exact:true });
  for (let i = 0; i < 6 && !(await resume.isVisible()); i++) {
    await tv.keyboard.press("Escape");
  }
  await resume.waitFor({timeout:5000});
  await tv.evaluate(target => {
    window.handoffFixture.holdDetail = true;
    window.handoffFixture.send(target);
  }, target);
  await tv.waitForFunction(() => !!window.handoffFixture.releaseDetail);
  await resume.click();
  await tv.waitForFunction(() => {
    const v = document.querySelector("[data-route-surface=true] video");
    return v && !v.paused && v.currentTime > 0;
  });
  await tv.evaluate(() => window.handoffFixture.releaseDetail());
  await prompt.waitFor();
  const newCode = code.replace('version:"1.0.0"', 'version:"1.0.1"');
  assert((await dispatch({ action:"import", params:{code:newCode} })).ok);
  const refreshed = tv.waitForResponse(response => response.url().endsWith("/__hpp_test_ipc")
    && response.request().postDataJSON().action === "list");
  await tv.evaluate(() => window.dispatchEvent(new Event("hpp.changed")));
  await refreshed;
  await prompt.getByRole("button", {name:"继续播放",exact:true}).click();
  await tv.waitForFunction(() => window.handoffFixture.last.event.reason === "sourceUnavailable");

  for (const [episodeId, positionSec] of [["progressive", 0], ["hls", 2]]) {
    const requestId = await tv.evaluate(target => window.handoffFixture.send(target), { ...target, episodeId, positionSec });
    const savedProgress = tv.waitForResponse(response => {
      if (!response.url().endsWith("/__hpp_test_ipc")) return false;
      const { action, params } = response.request().postDataJSON();
      return action === "library.progress.set" && params.episodeId === episodeId;
    });
    await prompt.getByRole("button", {name:"继续播放",exact:true}).click();
    await tv.waitForFunction(requestId => window.handoffFixture.last?.requestId === requestId &&
      window.handoffFixture.last.event.kind === "playing", requestId, { timeout: 7000 });
    const actual = await tv.evaluate(() => window.handoffFixture.playingPosition);
    assert(Math.abs(actual - positionSec) < 0.15, `${episodeId} reports playback at ${positionSec}s, got ${actual}s`);
    await savedProgress;
    const { value } = await dispatch({ action:"library.get", params:{ pluginId:target.pluginId, mediaId:target.mediaId } });
    assert.equal(value.lastProgress.episodeId, episodeId);
  }
  const torrentTarget = { ...target, pluginId: "fixture.handoff-bt", episodeId: "bt" };
  const beginTorrent = async () => {
    const requestId = await tv.evaluate(target => window.handoffFixture.send(target), torrentTarget);
    await prompt.getByRole("button", { name: "继续播放", exact: true }).click();
    await tv.waitForFunction(() => {
      return window.handoffFixture.last?.event.kind === "fail" ||
        [...document.querySelectorAll("button")].some(button => button.textContent === "播放 BT");
    });
    const last = await tv.evaluate(() => window.handoffFixture.last);
    assert.equal(last.event.kind, "start", "TV must keep the receipt pending until a local BT selection");
    assert.equal(torrentReads(), 0, "TV should wait for the selected torrent file before fetching bytes");
    await tv.getByRole("button", { name: "播放 BT", exact: true }).click();
    return requestId;
  };
  await beginTorrent();
  const files = tv.getByRole("region", { name: "选择种子文件", exact: true });
  await files.getByRole("button", { name: "取消选文件", exact: true }).click();
  await tv.waitForFunction(() => window.handoffFixture.last?.event.kind === "cancel");
  const torrentRequest = await beginTorrent();
  await files.getByRole("button", { name: /second\.mp4/ }).click();
  await tv.waitForFunction(requestId => window.handoffFixture.last?.requestId === requestId
    && window.handoffFixture.last.event.kind === "playing", torrentRequest);
  assert(torrentReads() > 0, "The TV decoded from the actual torrent transfer");
  assert(Math.abs(await tv.evaluate(() => window.handoffFixture.playingPosition) - torrentTarget.positionSec) < 0.15);
  await tv.close();
  report.passed.push("Android TV resumes the exact episode and position for MP4 (including zero) and HLS; active viewing needs local approval");
  report.passed.push("TV only acknowledges BT handoff after local file selection and decoding at the phone position");
}

export async function testPhonePlaybackHandoff({ browser, connectPage, dispatch, base, ui, root, report }) {
  const code = (await readFile(join(root, "tests/fixtures/plugin-local.js"), "utf8")).replaceAll("__FIXTURE_BASE__", base);
  assert((await dispatch({ action:"import", params:{code} })).ok);
  await dispatch({ action:"library.put", params:{pluginId:target.pluginId,item:{id:"one",title:"本地虚构影院"}} });
  await dispatch({ action:"library.progress.set", params:target });
  const phone = await browser.newPage({ userAgent: androidAgent, viewport:{width:390,height:844}, isMobile:true, hasTouch:true });
  await connectPage(phone);
  await phone.addInitScript(() => localStorage.setItem("hpp.preferences", JSON.stringify({
    homeMode:"multiple",homeIds:[],autoNext:true,
  })));
  await phone.goto(ui + "tests/plugins.html");
  await phone.evaluate(() => {
    const bridge = window.__TAURI_INTERNALS__;
    const invoke = bridge.invoke.bind(bridge);
    const tv = { id:"tv", name:"客厅电视", remark:"", online:true, connected:true, needsApproval:false, lastConnected:0 };
    window.phoneHandoff = { submitted:[], phase:"confirming", closed:0, cancelled:0, transferred:[] };
    bridge.invoke = async (name, args) => {
      if (name !== "phone_remote") return invoke(name, args);
      const state = window.phoneHandoff;
      const command = args.command;
      switch (command.kind) {
        case "list": return { saved:state.devices ?? [tv], nearby:[], smart:false, voiceEnabled:false, error:null, pending:{kind:"idle"} };
        case "handoffOpen": return { kind:"ready", connectionId:"connected-tv", created:false, supported:true };
        case "handoffStart": state.submitted.push(command.target); return { requestId:state.submitted.length };
        case "handoffState":
          if (state.offline) throw new Error("电视已断开，请重新连接。");
          if (state.hold) return new Promise(resolve => {
            state.deliver = () => resolve({ requestId:command.requestId, phase:"playing" });
          });
          return { requestId:command.requestId, phase:state.phase, reason:state.reason };
        case "handoffCancel": state.cancelled++; return null;
        case "handoffClose": state.closed++; return null;
        case "handoffTransferSource": state.transferred.push(command.pluginId); return { message:"请在电视上确认导入。" };
        default: return invoke(name, args);
      }
    };
  });
  await phone.getByRole("button", { name:"继续观看 · 本地虚构影院", exact:true }).click();
  const video = phone.locator("[data-route-surface=true] video");
  await video.waitFor();
  await phone.waitForFunction(() => document.querySelector("[data-route-surface=true] video")?.readyState >= 2);
  await video.evaluate(v => { v.pause(); v.currentTime = 2; });
  const send = phone.getByRole("button", { name:"在电视上继续看", exact:true });
  await send.click({timeout:5000});
  await phone.getByText("等电视确认", {exact:true}).waitFor();
  assert.deepEqual(await phone.evaluate(() => window.phoneHandoff.submitted[0]), target);
  await video.evaluate(v => v.play());
  assert.equal(await video.evaluate(v => v.paused), false);
  await phone.evaluate(() => { window.phoneHandoff.phase = "playing"; });
  await phone.getByText("已在电视上播放", {exact:true}).waitFor();
  assert.equal(await video.evaluate(v => v.paused), true);
  assert.equal(await phone.evaluate(() => window.phoneHandoff.closed), 0);
  await phone.getByRole("button",{name:"完成",exact:true}).click();
  await phone.evaluate(() => { window.phoneHandoff.phase = "failed"; window.phoneHandoff.reason = "sourceMissing"; });
  await send.click();
  const transfer = phone.getByRole("button", {name:"导入手机插件",exact:true});
  await transfer.waitFor();
  assert.deepEqual(await phone.evaluate(() => window.phoneHandoff.transferred), []);
  await transfer.click();
  await phone.getByText("请在电视上确认导入。", {exact:true}).waitFor();
  assert.deepEqual(await phone.evaluate(() => window.phoneHandoff.transferred), ["fixture.local"]);
  await phone.getByRole("button", { name:"完成", exact:true }).click();
  await phone.evaluate(() => {
    window.phoneHandoff.devices = ["客厅电视", "卧室电视"].map((name, index) => ({
      id: String(index), name, remark: "", online: true, connected: false, lastConnected: 0, needsApproval: false,
    }));
  });
  await send.click();
  const choose = phone.getByRole("button", { name:"客厅电视", exact:true });
  await choose.waitFor();
  await phone.evaluate(() => {
    Object.defineProperty(document, "hidden", { configurable:true, value:true });
    document.dispatchEvent(new Event("visibilitychange"));
    Reflect.deleteProperty(document, "hidden");
  });
  await choose.waitFor({ state:"hidden" });
  await send.click();
  await choose.waitFor({ timeout:4000 });
  await phone.getByRole("button", { name:"取消", exact:true }).click();
  await phone.evaluate(() => {
    window.phoneHandoff.devices = undefined;
    window.phoneHandoff.hold = true;
  });
  await send.click();
  await phone.waitForFunction(() => !!window.phoneHandoff.deliver);
  await phone.evaluate(() => {
    Object.defineProperty(document, "hidden", { configurable:true, value:true });
    document.dispatchEvent(new Event("visibilitychange"));
    Reflect.deleteProperty(document, "hidden");
  });
  await phone.waitForFunction(() => window.phoneHandoff.cancelled === 1, null, { timeout: 4000 });
  await phone.evaluate(() => { window.phoneHandoff.deliver(); window.phoneHandoff.deliver = null; });
  await send.click();
  await phone.waitForFunction(() => !!window.phoneHandoff.deliver);
  const previousUrl = await video.evaluate(v => v.currentSrc);
  await video.evaluate(v => v.dispatchEvent(new Event("ended")));
  await phone.waitForFunction(() => window.phoneHandoff.cancelled === 2, null, { timeout: 4000 });
  await phone.waitForFunction(url => {
    const v = document.querySelector("[data-route-surface=true] video");
    return v && v.currentSrc !== url && !v.paused && v.currentTime > 0.2;
  }, previousUrl);
  await phone.evaluate(() => window.phoneHandoff.deliver());
  await phone.waitForFunction(() => window.phoneHandoff.cancelled === 2);
  assert.equal(await video.evaluate(v => v.paused), false);
  await phone.evaluate(() => { window.phoneHandoff.offline = true; window.phoneHandoff.hold = false; });
  await send.click();
  await phone.getByText("电视接力结果未确认。", {exact:true}).waitFor({timeout:5000});
  assert.equal(await video.evaluate(v => v.paused), false);
  await phone.close();
  report.passed.push("Android phone sends the actual playhead, pauses only for playback receipt, and explicitly transfers a missing source");
}
