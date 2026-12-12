import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join, relative } from "node:path";
import { createInterface } from "node:readline";

export async function testLibrarySync({ page, browser, connectPage, dispatch, root, ui, report }) {
  const folder = await mkdtemp(join(tmpdir(), "hghub-library-sync-"));
  const host = spawn(join(process.env.CARGO_TARGET_DIR || join(root, "src-tauri/crates/hpp/target"),
    "debug/examples", process.platform === "win32" ? "dev_host.exe" : "dev_host"),
    [folder, "--relaxed"], { cwd: root, windowsHide: true, stdio: ["pipe", "pipe", "inherit"] });
  const pending = new Map();
  let serial = 0, closing = false;
  const ready = new Promise((resolve, reject) => {
    host.once("error", reject);
    host.once("exit", code => {
      const error = new Error("Second library host exited: " + code);
      if (!closing) reject(error);
      for (const request of pending.values()) {
        if (closing) request.resolve({ok:false,error:{code:"CANCELLED",message:"测试页面已关闭"}});
        else request.reject(error);
      }
      pending.clear();
    });
    createInterface({ input: host.stdout }).on("line", line => {
      const response = JSON.parse(line);
      if (response.ready) resolve();
      else {
        pending.get(response.id)?.resolve(response);
        pending.delete(response.id);
      }
    });
  });
  const secondDispatch = input => new Promise((resolve, reject) => {
    const id = ++serial;
    pending.set(id, { resolve, reject });
    host.stdin.write(JSON.stringify({ id, ...input }) + "\n");
  });

  let offline = false, data, version = 0;
  const dav = createServer(async (req, res) => {
    if (offline) { res.writeHead(503); return res.end(); }
    if (req.url !== "/library-v1.sync") { res.writeHead(404); return res.end(); }
    if (req.method === "GET") {
      if (!data) { res.writeHead(404); return res.end(); }
      res.writeHead(200, { ETag: '"' + version + '"' });
      return res.end(data);
    }
    if (req.method !== "PUT") { res.writeHead(405); return res.end(); }
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const matches = data ? req.headers["if-match"] === '"' + version + '"' : req.headers["if-none-match"] === "*";
    if (!matches) { res.writeHead(412); return res.end(); }
    data = Buffer.concat(chunks);
    version++;
    res.writeHead(201);
    res.end();
  });
  let other;
  try {
    await ready;
    await new Promise(resolve => dav.listen(0, "127.0.0.1", resolve));
    const connection = { url: "http://127.0.0.1:" + dav.address().port + "/" };
    const password = "browser library fixture";
    const configureWebView = (target, send) => {
      let enabled = false;
      return target.route("**/__hpp_test_ipc", async route => {
        const input = route.request().postDataJSON();
        let result;
        if (input.action === "library.sync.config") result = { ok:true, value:{configured:true,enabled} };
        else if (input.action === "library.sync.enable") {
          assert.equal(input.params.backupPassword, password);
          enabled = input.params.enabled;
          result = { ok:true, value:{configured:true,enabled} };
        } else if (input.action === "library.sync.run") {
          result = enabled ? await send({
            action:input.action, params:{direction:"merge",connection,backupPassword:password},
          }) : {ok:true,value:null};
        } else result = await send(input);
        await route.fulfill({ contentType:"application/json", body:JSON.stringify(result) });
      });
    };
    const op = async (send, action, params) => {
      const result = await send({ action, params });
      assert(result.ok, JSON.stringify(result));
      return result.value;
    };
    const item = { id:"show",title:"跨设备片库夹具" };
    const identity = { pluginId:"fixture.library.sync",mediaId:item.id };
    const code = 'export const meta={id:"fixture.library.sync",name:"片库夹具来源",version:"1.0.0",protocol:1};' +
      'export default ()=>({media:{getDetail({id}){return {id,title:"跨设备片库夹具",playlists:[{id:"main",episodes:[]}]};},' +
      'resolvePlayback(){return {streams:[{url:"https://example.test/clip.mp4",format:"progressive"}]};}}});';
    for (const send of [dispatch, secondDispatch]) {
      assert.equal((await op(send, "import", {code})).status, "ready");
    }
    await op(dispatch, "library.put", { pluginId:identity.pluginId,item,favorite:true });
    await op(dispatch, "library.progress.set", { ...identity,playlistId:"main",episodeId:"ep",positionSec:25 });
    other = await browser.newPage({ viewport:{width:1000,height:760} });
    await connectPage(other);
    await configureWebView(page, dispatch);
    await configureWebView(other, secondDispatch);
    const enable = async target => {
      await target.goto(ui + "tests/plugins.html");
      await target.getByRole("navigation", { name:"主导航" }).getByRole("button", { name:"设置",exact:true }).click();
      await target.getByText("WebDAV 片库同步", { exact:true }).click();
      await target.getByLabel("片库同步密码").fill(password);
      await target.getByRole("button", { name:"启用同步",exact:true }).click();
      await target.getByRole("status").filter({ hasText:"上次成功" }).waitFor();
    };
    await enable(page);
    await enable(other);
    await page.getByRole("navigation", { name:"主导航" }).getByRole("button", { name:"我的",exact:true }).click();
    await other.getByRole("navigation", { name:"主导航" }).getByRole("button", { name:"我的",exact:true }).click();
    await other.getByText(item.title, {exact:true}).waitFor();

    offline = true;
    const card = page.locator(".hpp-local-entry").filter({ hasText:item.title });
    await card.locator("summary").click();
    await card.getByRole("button", {name:"取消本地收藏",exact:true}).click();
    await card.waitFor({ state:"detached" });
    await op(secondDispatch, "library.tracking.sync", {
      pluginId:identity.pluginId,item,enable:true,playlistId:"main",episodes:[{id:"ep",index:1,label:"第一集"}],
    });
    await other.getByRole("navigation", { name:"主导航" }).getByRole("button", { name:"设置",exact:true }).click();
    await other.getByText("WebDAV 片库同步", { exact:true }).click();
    await other.getByRole("button", {name:"立即同步",exact:true}).click();
    await other.getByRole("alert").waitFor();

    offline = false;
    const synced = target => target.waitForResponse(response => response.url().endsWith("/__hpp_test_ipc") &&
      response.request().postDataJSON().action === "library.sync.run");
    const onReconnect = synced(page);
    await page.evaluate(() => window.dispatchEvent(new Event("online")));
    assert((await (await onReconnect).json()).ok);
    const secondSync = synced(other);
    await other.getByRole("button", {name:"立即同步",exact:true}).click();
    assert((await (await secondSync).json()).ok);
    await other.getByRole("alert").waitFor({state:"detached"});
    const reconnectAgain = synced(page);
    await page.evaluate(() => window.dispatchEvent(new Event("online")));
    assert((await (await reconnectAgain).json()).ok);
    const entry = await op(dispatch, "library.get", identity);
    assert.equal(entry.favorite, false);
    assert.equal(entry.tracking, true);
    assert.equal(entry.lastProgress.positionSec, 25);
    await page.getByText(item.title, { exact:true }).waitFor();
    await page.getByText("追更中", { exact:true }).waitFor();
    report.passed.push("两个独立 Rust 宿主验证 WebDAV 片库界面、离线改动、重连、收藏删除与追更");
  } finally {
    closing = true;
    await other?.close();
    dav.close();
    if (host.exitCode === null) {
      const exited = once(host, "exit");
      host.stdin.end();
      await exited;
    }
    assert(relative(tmpdir(), folder).startsWith("hghub-library-sync-"));
    await rm(folder, { recursive:true, force:true });
  }
}
