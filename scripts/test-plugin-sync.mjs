import { openPluginCenter } from "./frontend-navigation.mjs";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { join } from "node:path";

export async function testPluginSync({ page, dispatch, root, report }) {
  let body;
  let revision = 0;
  const file = "/dav/hghub-plugin-config.json";
  const installId = "fixture.sync-install";
  const fixture = await readFile(join(root, "src-tauri/crates/hpp/tests/fixtures/synthetic.js"), "utf8");
  let sourceReads = 0;
  let sourceAvailable = true;
  const server = createServer(async (request, response) => {
    if (request.url === "/source/missing.js") {
      sourceReads++;
      if (request.headers.authorization) {
        response.writeHead(400).end();
      } else if (!sourceAvailable) {
        response.writeHead(404).end();
      } else {
        response.writeHead(200).end(fixture.replace("fixture.source", installId).replace("虚构影视源", "同步补装源"));
      }
      return;
    }
    if (request.headers.authorization !== "Basic ZGF2OmZpeHR1cmU=") {
      response.writeHead(401).end();
      return;
    }
    if (request.method === "PROPFIND" && request.url === "/dav/" && request.headers.depth === "0") {
      response.writeHead(207).end('<D:multistatus xmlns:D="DAV:"/>');
      return;
    }
    if (request.url !== file) {
      response.writeHead(404).end();
      return;
    }
    const etag = `"${revision}"`;
    if (request.method === "GET") {
      if (body === undefined) response.writeHead(404).end();
      else response.writeHead(200, { "Content-Type": "application/json", ETag: etag }).end(body);
    } else if (request.method === "PUT") {
      if (request.headers["content-type"] !== "application/octet-stream") {
        response.writeHead(415).end();
        return;
      }
      const accepted = body === undefined ? request.headers["if-none-match"] === "*" : request.headers["if-match"] === etag;
      if (!accepted) {
        response.writeHead(412).end();
        return;
      }
      const chunks = [];
      for await (const chunk of request) chunks.push(chunk);
      body = Buffer.concat(chunks);
      assert.equal(body.subarray(0, 8).toString(), "HGHUBBK\x01");
      revision++;
      response.writeHead(201).end();
    } else {
      response.writeHead(405).end();
    }
  });
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));

  try {
    let savedConnection;
    await page.route("**/__hpp_test_ipc", async route => {
      const request = route.request().postDataJSON();
      let response;
      if (request.action === "sync.connection") {
        response = { ok: true, value: savedConnection ?? null };
      } else if (request.action === "sync.test") {
        response = await dispatch(request);
        if (response.ok) {
          const { url, username, password } = request.params;
          savedConnection = { url, username, password };
          response.value = { saved: true };
        }
      } else {
        return route.fallback();
      }
      await route.fulfill({ json: response });
    });
    const id = "fixture.sync-ui";
    const code = fixture.replace("fixture.source", id).replace("虚构影视源", "同步测试源");
    assert.equal((await dispatch({ action: "import", params: { code } })).ok, true);
    await page.setViewportSize({ width: 390, height: 844 });
    await page.addInitScript(() => {
      Object.defineProperty(navigator, "userAgent", { value: "Mozilla/5.0 (Linux; Android 15) Chrome/136.0 Mobile Safari/537.36" });
    });
    await page.reload();
    await openPluginCenter(page);
    const toggle = page.getByRole("switch", { name: "启用 同步测试源", exact: true });
    const openSync = page.getByRole("button", { name: "WebDAV 同步", exact: true });
    const back = page.getByRole("button", { name: "返回", exact: true });
    await toggle.waitFor();
    await openSync.click();
    const panel = page.getByRole("region", { name: "WebDAV 同步" });
    assert.equal(await panel.getByRole("radio", { name: "合并", exact: true }).isChecked(), true);
    assert.equal(await panel.getByLabel("WebDAV 地址").isVisible(), true);
    assert.equal(await panel.getByLabel("WebDAV 地址").inputValue(), "https://dav.jianguoyun.com/dav/HGhub/");
    assert.equal(await panel.getByLabel("坚果云账号邮箱").isVisible(), true);
    assert.equal(await panel.getByLabel("坚果云第三方应用密码").isVisible(), true);
    const directory = `http://127.0.0.1:${server.address().port}/dav/`;
    await panel.getByLabel("WebDAV 地址").fill(directory);
    await panel.getByLabel("WebDAV 账号").fill("dav");
    await panel.getByLabel("WebDAV 密码").fill("wrong");
    await panel.getByRole("button", { name: "测试连接" }).click();
    await panel.getByRole("alert").waitFor();
    assert.equal(await panel.getByRole("button", { name: "上传备份" }).isEnabled(), false);
    await panel.getByLabel("WebDAV 密码").fill("fixture");
    await panel.getByRole("button", { name: "测试连接" }).click();
    await panel.getByText("连接成功", { exact: true }).waitFor();
    assert.equal(await page.evaluate(() => localStorage.getItem("hpp.webdav.connection")), null);

    const password = panel.getByLabel("备份密码", { exact: true });
    const passphrase = "browser backup passphrase";
    const upload = panel.getByRole("button", { name: "上传备份" });
    const confirm = panel.getByRole("button", { name: "确认上传" });
    const cancel = panel.getByRole("button", { name: "取消" });
    assert.equal(await upload.isEnabled(), false);
    await password.fill(passphrase);
    await upload.click();
    await panel.getByText("已上传完整插件备份", { exact: true }).waitFor();
    assert.equal(revision, 1);

    const remote = { version: 2, plugins: {
      [id]: { enabled: true, settings: {}, source: { location: "https://test.example/already-installed.js", kind: "hpp" } },
    }, groups: {}, order: [id], subscriptions: [] };
    const groupKey = "f".repeat(64);
    const subscription = "https://test.example/source/list.json";
    remote.plugins["fixture.missing"] = { enabled: true, settings: {} };
    remote.groups[groupKey] = false;
    remote.order.push("fixture.missing");
    remote.subscriptions.push({ location: subscription, kind: "kazumi" });
    body = JSON.stringify(remote);
    revision++;

    await upload.click();
    await panel.getByRole("heading", { name: "合并到远端" }).waitFor();
    await confirm.waitFor();
    await cancel.click();
    assert.equal(revision, 2);
    await upload.click();
    await panel.getByText("保留 1 个远端独有插件组", { exact: true }).waitFor();
    await confirm.click();
    await panel.getByText("已上传完整插件备份", { exact: true }).waitFor();
    assert.equal(revision, 3);

    await back.click();
    await toggle.click();
    await page.waitForFunction(() => document.querySelector('[role="switch"][aria-label="启用 同步测试源"]')?.getAttribute("aria-checked") === "false");
    await openSync.click();
    await panel.getByRole("button", { name: "测试连接" }).click();
    await panel.getByText("连接成功", { exact: true }).waitFor();
    const pull = panel.getByRole("button", { name: "拉取同步" });
    assert.equal((await dispatch({ action: "updates.state", params: {} })).value.subscriptions.length, 0);
    const preferences = await page.evaluate(() => JSON.parse(localStorage.getItem("hpp.preferences")));
    await password.fill("wrong backup passphrase");
    await pull.click();
    await panel.getByText(/备份密码不正确/).waitFor();
    await password.fill(passphrase);
    await pull.click();
    await panel.getByText("已应用远端插件配置，1 个插件未安装", { exact: true }).waitFor();
    await panel.getByText("未安装的插件", { exact: true }).click();
    await panel.getByText("fixture.missing · 备份中无可用下载地址", { exact: true }).waitFor();
    const list = await dispatch({ action: "list", params: {} });
    assert.deepEqual(list.value.map(plugin => plugin.meta.id), [id]);
    assert.equal(list.value[0].configuredEnabled, true);
    assert.equal((await dispatch({ action: "updates.state", params: {} })).value.subscriptions[0].location, subscription);
    assert.deepEqual(await page.evaluate(() => JSON.parse(localStorage.getItem("hpp.preferences"))), preferences);

    const withoutSubscription = structuredClone(remote);
    withoutSubscription.subscriptions = [];
    body = JSON.stringify(withoutSubscription);
    revision++;
    await pull.click();
    await panel.getByText("1 个插件未安装", { exact: true }).waitFor();
    await panel.getByRole("radio", { name: "覆盖", exact: true }).check();
    assert.equal((await dispatch({ action: "updates.state", params: {} })).value.subscriptions.length, 1);
    await pull.click();
    await panel.getByText("已应用远端插件配置，1 个插件未安装", { exact: true }).waitFor();
    assert.equal((await dispatch({ action: "updates.state", params: {} })).value.subscriptions.length, 0);

    await upload.click();
    await panel.getByRole("heading", { name: "覆盖远端配置" }).waitFor();
    await confirm.click();
    await panel.getByText("已上传完整插件备份", { exact: true }).waitFor();
    const overwritten = await dispatch({
      action: "sync.download",
      params: { url: directory, username: "dav", password: "fixture", backupPassword: passphrase, order: [id] },
    });
    assert.equal(overwritten.ok, true);
    assert.deepEqual(overwritten.value.missing, []);
    await dispatch({ action: "sync.discard", params: { token: overwritten.value.token } });

    const restorable = { version: 2, plugins: {}, groups: {}, order: [], subscriptions: [] };
    restorable.plugins[installId] = {
      enabled: true, settings: {}, source: {
        location: new URL("/source/missing.js", directory).href, kind: "hpp",
      },
    };
    restorable.order.push(installId);
    body = JSON.stringify(restorable);
    revision++;
    assert.equal(sourceReads, 0);
    await pull.click();
    await panel.getByText("已安装 1 个插件并应用配置", { exact: true }).waitFor();
    assert.equal(sourceReads, 1);
    assert.equal(await panel.getByRole("heading", { name: "应用前预览" }).count(), 0);
    await upload.click();
    await confirm.click();
    await panel.getByText("已上传完整插件备份", { exact: true }).waitFor();
    sourceAvailable = false;
    assert.equal((await dispatch({ action: "remove", params: { id: installId } })).ok, true);
    await pull.click();
    await panel.getByText("已安装 1 个插件并应用配置", { exact: true }).waitFor();
    assert.equal(sourceReads, 1);
    await back.click();
    await panel.waitFor({ state: "hidden" });
    await page.getByRole("switch", { name: "启用 同步补装源", exact: true }).waitFor();
    await openSync.click();
    await panel.getByRole("button", { name: "测试连接" }).click();
    await panel.getByText("连接成功", { exact: true }).waitFor();
    assert.equal(await panel.getByLabel("WebDAV 地址").inputValue(), directory);
    assert.equal(await panel.getByLabel("WebDAV 账号").inputValue(), "dav");
    assert.equal(await panel.getByLabel("WebDAV 密码").inputValue(), "fixture");
    await page.reload();
    await openPluginCenter(page);
    await openSync.click();
    await panel.getByRole("button", { name: "测试连接" }).click();
    await panel.getByText("连接成功", { exact: true }).waitFor();
    await panel.getByLabel("WebDAV 地址").fill(directory + "other/");
    assert.equal(await panel.getByLabel("WebDAV 密码").inputValue(), "");
    report.passed.push("Android layout uploads full encrypted backups, restores missing plugins from archived files and legacy URLs in one action, and restores the saved WebDAV connection");
  } finally {
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
  }
}
