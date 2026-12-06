import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import { chromium } from "playwright-core";
import { createServer } from "vite";

test("phone remote voice", async t => {
  const vite = await createServer({
    server: { host: "127.0.0.1", port: 0, strictPort: false },
    optimizeDeps: { noDiscovery: true, include: ["react", "react-dom", "react-dom/client", "react/jsx-runtime", "react/jsx-dev-runtime"] },
    plugins: [{
      name: "phone-voice-fixture",
      resolveId(id) { if (id === "virtual:phone-voice") return "\0" + id; },
      load(id) {
        if (id !== "\0virtual:phone-voice") return;
        return `
          import { createElement } from "react";
          import { createRoot } from "react-dom/client";
          import "/src/index.css";
          import { PhoneRemotePanel, SmartRemoteSettings } from "/src/remote/PhoneRemote.tsx";
          const settings = location.search === "?settings";
          createRoot(document.getElementById("root")).render(settings
            ? createElement(SmartRemoteSettings, { onBack() {} })
            : createElement(PhoneRemotePanel, { active: true, openSmart() {} }));
        `;
      },
    }],
  });
  let browser;
  try {
    await vite.listen();
    browser = await chromium.launch(process.env.BROWSER_EXECUTABLE
      ? { executablePath: process.env.BROWSER_EXECUTABLE }
      : { channel: process.platform === "win32" ? "chrome" : undefined });
    const page = await browser.newPage({ viewport: { width: 390, height: 844 } });
    page.setDefaultTimeout(5000);
    const pageErrors = [];
    page.on("pageerror", error => pageErrors.push(error.message));
    const [html, css] = await Promise.all([
      readFile(new URL("../src/remote/web.html", import.meta.url), "utf8"),
      readFile(new URL("../src/remote/web.css", import.meta.url), "utf8"),
    ]);
    await page.addInitScript(({ html, css }) => {
      window.fixture = { actions: [], commands: [], progress: { text: "", endpoint: false }, final: "" };
      const fixture = window.fixture;
      fixture.voiceStatus = location.search === "?settings" ? "unavailable" : "ready";
      fixture.modelProgress = { state: "idle" };
      fixture.downloadResult = fixture.modelProgress;
      const tv = { id: "tv-test", name: "客厅电视", online: true };
      window.__TAURI_INTERNALS__ = { invoke(_name, { command }) {
        fixture.commands.push(command.kind);
        switch (command.kind) {
          case "list": return Promise.resolve({
            saved: [tv], nearby: [], smart: true, voiceEnabled: true, pending: { kind: "idle" },
          });
          case "connect": return Promise.resolve({ kind: "connected", ...tv });
          case "loadPage": return Promise.resolve({ html, css, smartCommands: true });
          case "voiceStatus": return Promise.resolve({ status: fixture.voiceStatus });
          case "voiceModelProgress": return Promise.resolve(fixture.modelProgress);
          case "voiceModelDownload":
            if (fixture.readableOnDownload) fixture.voiceStatus = "ready";
            fixture.modelProgress = fixture.downloadResult;
            return Promise.resolve(fixture.modelProgress);
          case "voiceProgress": return Promise.resolve(fixture.progress);
          case "voiceListen": return new Promise(resolve => { fixture.finish = resolve; });
          case "voiceStop": fixture.finish({ text: fixture.final }); break;
          case "voiceCancel": fixture.finish({ text: "" }); break;
          case "action": fixture.actions.push(command.action); return Promise.resolve({ message: "已发送" });
          case "state": return Promise.resolve({
            field: fixture.field ?? null,
            ...(fixture.playback && command.playback === fixture.playback.id ? {} : {
              playback: fixture.playback && command.page === 1 ? fixture.playbackPageTwo : fixture.playback,
            }),
          });
        }
        return Promise.resolve();
      } };
    }, { html, css });
    const origin = vite.resolvedUrls.local[0];
    const fixturePage = await vite.transformIndexHtml("/", '<div id="root"></div><script type="module" src="/@id/__x00__virtual:phone-voice"></script>');
    await page.route(url => url.origin === new URL(origin).origin && url.pathname === "/", route => route.fulfill({
      contentType: "text/html",
      body: fixturePage,
    }));
    await page.goto(origin);
    await page.getByRole("button", { name: "连接", exact: true }).click().catch(error => {
      if (pageErrors.length) throw new Error(pageErrors.join("\n"), { cause: error });
      throw error;
    });
    await t.test("the paired phone shows playback and selects a television episode", async () => {
      const playing = page.getByRole("region", { name: "正在播放" });
      const playback = {
        id: "ba24eb95-2550-4b2e-83d4-196b8c22ccaa", title: "虚构剧集", episodeLabel: "第 1 集",
        currentIndex: 1, previous: false, next: true, selectable: true, more: true, page: 0, pageSize: 50, total: 52,
        rate: 1, rates: [0.5, 0.75, 1, 1.25, 1.5, 2],
        episodes: [{ index: 1, label: "第 1 集", locked: false }, { index: 2, label: "第 2 集", locked: true }, { index: 5, label: "第 5 集", locked: false }],
      };
      assert.equal(await playing.count(), 0);
      await page.evaluate(value => { window.fixture.playback = value; }, playback);
      await playing.getByRole("heading", { name: playback.title }).waitFor({ timeout: 3500 });
      assert(await playing.getByRole("button", { name: "上一集" }).isDisabled());
      const speed = playing.getByRole("combobox", { name: "播放速度" });
      assert.equal(await speed.inputValue(), "1");
      await speed.selectOption("1.5");
      await page.waitForFunction(() => window.fixture.actions.length > 0);
      assert.deepEqual(await page.evaluate(() => window.fixture.actions.at(-1)), { kind: "setRate", rate: 1.5, playback: playback.id });

      async function choose(name, action) {
        const count = await page.evaluate(() => window.fixture.actions.length);
        await playing.getByRole("button", { name, exact: true }).click();
        await page.waitForFunction(length => window.fixture.actions.length > length, count);
        assert.deepEqual(await page.evaluate(() => window.fixture.actions.at(-1)), action);
      }

      await choose("下一集", { kind: "episode", direction: "next", playback: playback.id });
      await playing.getByRole("button", { name: "选集", exact: true }).click();
      assert.equal(await playing.getByRole("button", { name: "第 1 集" }).getAttribute("aria-current"), "true");
      assert(await playing.getByRole("button", { name: "第 2 集" }).isDisabled());
      await choose("第 5 集", { kind: "selectEpisode", index: 5, playback: playback.id });

      const next = { ...playback, id: "8492a21b-dad5-455d-86fe-51ccd70b4294", episodeLabel: "第 5 集", currentIndex: 5, previous: true, next: false, rate: 1.5 };
      await page.evaluate(value => {
        window.fixture.playback = value;
        window.fixture.playbackPageTwo = { ...value, page: 1, episodes: [{ index: 51, label: "第 51 集", locked: false }] };
      }, next);
      await playing.locator('button[aria-current="true"]').filter({ hasText: "第 5 集" }).waitFor({ timeout: 3500 });
      assert.equal(await speed.inputValue(), "1.5");
      assert(await playing.getByRole("button", { name: "下一集" }).isDisabled());
      await choose("上一集", { kind: "episode", direction: "previous", playback: next.id });
      await playing.getByRole("combobox", { name: "分集范围" }).selectOption("1");
      await choose("第 51 集", { kind: "selectEpisode", index: 51, playback: next.id });
      await choose("加载更多分集", { kind: "loadEpisodes", playback: next.id });
      await page.evaluate(() => { window.fixture.playback = null; window.fixture.actions = []; });
      await playing.waitFor({ state: "hidden", timeout: 3500 });
    });
    const voice = page.getByRole("button", { name: "语音", exact: true });
    await voice.waitFor();
    assert.equal(await page.getByRole("button", { name: "智能指令", exact: true }).count(), 0);
    await voice.click();
    const dialog = page.getByRole("dialog", { name: "离线语音指令" });
    const preview = dialog.getByRole("region", { name: "实时转写" });
    const hold = dialog.getByRole("button", { name: "按住说话" });
    await hold.waitFor();
    assert.equal(await page.evaluate(() => window.fixture.commands.includes("voicePrepare")), true);
    assert.equal(await page.evaluate(() => window.fixture.commands.includes("voiceListen")), false);

    const bounds = await hold.boundingBox();
    await page.mouse.move(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2);
    await page.mouse.down();
    await page.evaluate(() => {
      window.fixture.progress = { text: "暂停", endpoint: true };
      window.fixture.final = "搜索火影忍者";
    });
    await page.waitForFunction(element => element.textContent === "暂停", await preview.elementHandle());
    assert.deepEqual(await page.evaluate(() => window.fixture.actions), []);
    await page.mouse.up();
    await page.waitForFunction(() => window.fixture.actions.length === 1);
    assert.deepEqual(await page.evaluate(() => window.fixture.actions[0]), { kind: "search", query: "火影忍者" });
    assert.equal(await page.getByRole("textbox", { name: "指令", exact: true }).count(), 0);

    await voice.click();
    await dialog.getByRole("radio", { name: "停顿自动发送" }).check();
    const pollsBeforeAuto = await page.evaluate(() => window.fixture.commands.filter(kind => kind === "voiceProgress").length);
    await page.evaluate(() => { window.fixture.progress = { text: "", endpoint: true }; });
    await dialog.getByRole("button", { name: "开始录音" }).click();
    await page.waitForFunction(count => window.fixture.commands.filter(kind => kind === "voiceProgress").length > count, pollsBeforeAuto);
    assert.equal(await page.evaluate(() => window.fixture.actions.length), 1);
    await page.evaluate(() => {
      window.fixture.field = { id: "note", label: "备注" };
      window.fixture.progress = { text: "继续播放", endpoint: true };
      window.fixture.final = "继续播放";
    });
    await page.waitForFunction(() => window.fixture.actions.length === 2);
    const result = await page.evaluate(() => window.fixture);
    assert.equal(result.commands.filter(kind => kind === "voiceStop").length, 2);
    await dialog.waitFor({ state: "hidden" });
    await voice.click();
    await page.evaluate(() => { window.fixture.progress = { text: "暂停", endpoint: false }; });
    await dialog.getByRole("button", { name: "开始录音" }).click();
    await page.waitForFunction(element => element.textContent === "暂停", await preview.elementHandle());
    await dialog.getByRole("button", { name: "取消", exact: true }).click();
    await dialog.waitFor({ state: "hidden" });
    assert.deepEqual(await page.evaluate(() => window.fixture.actions), [
      { kind: "search", query: "火影忍者" },
      { kind: "resume" },
    ]);
    await t.test("fills an available field with non-command speech", async () => {
      await voice.click();
      await dialog.getByRole("button", { name: "开始录音" }).click();
      await page.evaluate(() => {
        window.fixture.progress = { text: "这是文字", endpoint: true };
        window.fixture.final = "这是一段测试文字。";
      });
      await page.waitForFunction(() => window.fixture.actions.length === 3, undefined, { timeout: 3000 });
      assert.deepEqual(await page.evaluate(() => window.fixture.actions.at(-1)), {
        kind: "fill", field: "note", value: "这是一段测试文字。", public: false,
      });
    });
    await t.test("shows feedback without opening a text form when the television has no field", async () => {
      await voice.click();
      await dialog.getByRole("button", { name: "开始录音" }).click();
      await page.evaluate(() => {
        window.fixture.field = null;
        window.fixture.progress = { text: "这也是文字", endpoint: true };
        window.fixture.final = "春天的风吹过河边。";
      });
      await page.getByText("没有匹配到指令。选中电视上的输入框后，可以用语音填字。", { exact: true }).waitFor();
      assert.equal(await page.getByRole("textbox", { name: "指令", exact: true }).count(), 0);
      assert.equal(await page.evaluate(() => window.fixture.actions.length), 3);
    });
    assert.deepEqual(pageErrors, []);
    await t.test("reports a downloaded model that the recognizer cannot read", async () => {
      await page.goto(origin + "?settings");
      await page.getByRole("button", { name: "下载语音模型", exact: true }).click();
      await page.getByText("模型已下载，暂不可用", { exact: true }).waitFor();
      assert.equal(await page.getByRole("button", { name: "下载语音模型", exact: true }).count(), 0);
    });
    await t.test("refreshes readiness when the downloader reports the model is already installed", async () => {
      await page.goto(origin + "?settings");
      await page.evaluate(() => { window.fixture.readableOnDownload = true; });
      await page.getByRole("button", { name: "下载语音模型", exact: true }).click();
      await page.getByText("已下载 · 普通话、英语可用", { exact: true }).waitFor();
      assert.equal(await page.getByRole("button", { name: "下载语音模型", exact: true }).count(), 0);
    });
    await t.test("replaces progress with confirmation after download and install", async () => {
      await page.goto(origin + "?settings");
      await page.evaluate(() => { window.fixture.downloadResult = { state: "downloading", percent: 55 }; });
      await page.getByRole("button", { name: "下载语音模型", exact: true }).click();
      await page.getByRole("progressbar").waitFor();
      await page.evaluate(() => {
        window.fixture.voiceStatus = "ready";
        window.fixture.modelProgress = { state: "idle" };
      });
      await page.getByText("已下载 · 普通话、英语可用", { exact: true }).waitFor();
      assert.equal(await page.getByRole("button", { name: "下载语音模型", exact: true }).count(), 0);
    });
  } finally {
    await browser?.close();
    await vite.close();
  }
});
