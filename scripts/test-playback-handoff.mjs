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

export async function testPhonePlaybackHandoff({ browser, connectPage, dispatch, base, ui, root, report }) {
  const code = (await readFile(join(root, "tests/fixtures/plugin-local.js"), "utf8")).replaceAll("__FIXTURE_BASE__", base);
  assert((await dispatch({ action:"import", params:{code} })).ok);
  await dispatch({ action:"library.put", params:{pluginId:target.pluginId,item:{id:"one",title:"本地虚构影院"}} });
  await dispatch({ action:"library.progress.set", params:target });
  const phone = await browser.newPage({ userAgent: androidAgent, viewport:{width:390,height:844}, isMobile:true, hasTouch:true });
  await connectPage(phone);
  await phone.addInitScript(() => localStorage.setItem("hpp.preferences", JSON.stringify({
    homeMode:"multiple",homeIds:[],autoNext:false,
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
  await phone.getByRole("button", { name:"取消", exact:true }).click();
  const previousUrl = await video.evaluate(v => v.currentSrc);
  await phone.getByRole("button", { name:"下一集", exact:true }).click();
  await phone.waitForFunction(url => {
    const v = document.querySelector("[data-route-surface=true] video");
    return v && v.currentSrc !== url && !v.paused && v.currentTime > 0.2;
  }, previousUrl);
  await phone.evaluate(() => window.phoneHandoff.deliver());
  await phone.waitForFunction(() => window.phoneHandoff.cancelled === 1);
  assert.equal(await video.evaluate(v => v.paused), false);
  await phone.close();
  report.passed.push("Android phone sends the actual playhead, pauses only for playback receipt, and explicitly transfers a missing source");
}
