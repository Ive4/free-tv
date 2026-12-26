import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { join } from "node:path";

const cacheFixture = {
  images: { limitMb: 256, usedBytes: 1024 }, video: { limitMb: 512, usedBytes: 2048 },
  plugins: { usedBytes: 0 }, content: { usedBytes: 0 }, http: { usedBytes: 0 },
  subtitles: { usedBytes: 0 }, downloads: { usedBytes: 0 },
};
const androidAgent = "Mozilla/5.0 (Linux; Android 13) AppleWebKit/537.36 Chrome/130.0.0.0 Safari/537.36";

async function auditTvButtons(page, report, surface, scope = page.locator(".win-root"), focusName) {
  const scroll = await scope.evaluateHandle(root => [root, ...root.querySelectorAll("*")]
    .filter(element => element.scrollHeight > element.clientHeight || element.scrollWidth > element.clientWidth)
    .map(element => [element, element.scrollLeft, element.scrollTop]));
  const controls = await scope.evaluateHandle(root => [...root.querySelectorAll("button, a[href], summary, input:not([type=hidden]), select, textarea, [tabindex='0']")].filter(element => {
    const closed = element.closest("details:not([open])");
    return !element.closest("[hidden], [inert], [aria-hidden=true]") &&
      !element.matches(":disabled, [aria-disabled=true]") &&
      (!closed || closed.querySelector(":scope > summary")?.contains(element)) &&
      !!element.getClientRects().length && getComputedStyle(element).visibility === "visible";
  }));
  const initial = await page.evaluateHandle(() => document.activeElement);
  try {
    const names = await controls.evaluate(elements => elements.map(element => ({
      button: element.matches("button, summary"),
      name: (element.getAttribute("aria-label") || element.innerText || element.getAttribute("title") || element.tagName).trim(),
    })));
    const directions = ["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight"];
    const edges = [];
    for (const [index, { name }] of names.entries()) {
      const row = [];
      for (const direction of directions) {
        const focused = await page.evaluate(({ items, index }) => {
          const element = items[index];
          element.focus();
          return element === document.activeElement;
        }, { items: controls, index });
        assert(focused, `${surface} / ${name} cannot receive focus`);
        await page.keyboard.press(direction);
        const target = await controls.evaluate(elements => {
          const active = document.activeElement;
          return { index: elements.indexOf(active), name: active?.getAttribute("aria-label") || active?.textContent?.trim().slice(0, 60) || active?.tagName };
        });
        assert(target.index >= 0, `${surface} / ${name} moved outside the focus snapshot on ${direction}: ${target.name}`);
        row.push(target.index);
      }
      edges.push(row);
    }
    const start = await page.evaluate(({ items, initial }) => items.indexOf(initial), { items: controls, initial });
    const paths = new Map([[start >= 0 ? start : 0, []]]);
    for (const [index, path] of paths) {
      for (const [direction, target] of (edges[index] ?? []).entries()) {
        if (!paths.has(target)) paths.set(target, [...path, { key: directions[direction], name: names[target].name }]);
      }
    }
    const missing = names.filter(({ button }, index) => button && !paths.has(index)).map(({ name }) => name);
    (report.tvFocus ??= []).push({ surface, buttons: names.filter(({ button }) => button).length, moves: names.length * directions.length, missing });
    if (focusName) {
      const path = paths.get(names.findIndex(({ name }) => name === focusName));
      assert(path, `${surface} / ${focusName} is unreachable with direction keys`);
      return path;
    }
  } finally {
    await initial.evaluate(element => element instanceof HTMLElement && element.focus({ preventScroll: true }));
    await scroll.evaluate(items => {
      for (const [element, left, top] of items) element.scrollTo(left, top);
    });
    await Promise.all([controls.dispose(), initial.dispose(), scroll.dispose()]);
  }
}

async function assertCoverFocus(button, coverSelector) {
  assert.deepEqual(await button.evaluate((element, selector) => {
    const cover = getComputedStyle(element.querySelector(selector));
    const host = getComputedStyle(element);
    const hasHoverFeedback = cover.filter !== "none" ||
      (host.backgroundColor !== "rgba(0, 0, 0, 0)" && host.backgroundColor !== "transparent");
    return [document.activeElement === element, host.outlineStyle, cover.outlineStyle, hasHoverFeedback];
  }, coverSelector), [true, "none", "none", true]);
}

export async function testAndroidTv({ browser, connectPage, dispatch, base, ui, root, report, voiceOnly = false }) {
  const page = await browser.newPage({ userAgent: androidAgent + " HGhubTV", viewport: { width: 1280, height: 720 } });
  await connectPage(page);
  await page.addInitScript(() => {
    localStorage.setItem("hpp.preferences", JSON.stringify({ homeMode: "all", autoNext: false }));
    localStorage.setItem("hpp.motionLevel", JSON.stringify("off"));
    if (localStorage.getItem("hghub.tvRemoteEnabled") === null) {
      localStorage.setItem("hghub.tvRemoteEnabled", "false");
    }
  });
  await page.goto(`${ui}tests/plugins.html`);
  const nav = page.getByRole("navigation", { name: "主导航" });
  const home = nav.getByRole("button", { name: "首页", exact: true });
  const search = nav.getByRole("button", { name: "搜索", exact: true });
  const focused = async locator => {
    await page.waitForFunction(element => element === document.activeElement, await locator.elementHandle(), { timeout: 3000 });
  };
  const press = key => page.keyboard.press(key);
  await focused(home);
  await auditTvButtons(page, report, "首页 · 未安装片源");
  await press("ArrowRight");
  await focused(search);
  assert.equal(await home.getAttribute("aria-current"), "page");
  await press("Enter");
  assert.equal(await search.getAttribute("aria-current"), "page");
  await press("Escape");
  assert.equal(await home.getAttribute("aria-current"), "page");

  await press("ArrowDown");
  const add = page.getByRole("button", { name: "添加片源", exact: true });
  await focused(add);
  await press("Enter");
  await page.getByRole("heading", { name: "插件中心", exact: true }).waitFor();
  await auditTvButtons(page, report, "插件中心 · 未安装");
  await press("Escape");
  await focused(add);

  assert.equal(await nav.getByRole("button", { name: "手机遥控" }).count(), 0);
  await nav.getByRole("button", { name: "我的", exact: true }).click();
  assert.equal(await page.getByRole("button", { name: /^手机遥控/ }).count(), 0);
  await nav.getByRole("button", { name: "设置", exact: true }).click();
  await page.locator(".cinema-settings").waitFor();
  assert.equal(await page.getByRole("button", { name: /^智能服务/ }).count(), 0);
  const remote = page.getByRole("button", { name: /^手机遥控/ });
  await remote.getByText("已关闭", { exact: true }).waitFor();
  assert(await remote.evaluate(button => !!button.closest("[data-tv-local]")));
  await page.clock.install();
  await page.evaluate(cache => {
    const bridge = window.__TAURI_INTERNALS__;
    const invoke = bridge.invoke.bind(bridge);
    let generation = 0;
    let pending = null;
    let finishPlaybackAction;
    window.sendRemotePlaybackAction = action => new Promise(resolve => {
      pending = { ticket: crypto.randomUUID(), action };
      finishPlaybackAction = resolve;
    });
    bridge.invoke = (command, args) => {
      if (command === "hpp_manage" && args.action === "cache.state") {
        return Promise.resolve(cache);
      }
      if (command === "model_cache") return Promise.resolve({ usedBytes: 0, busy: false });
      if (command === "tv_remote_start") {
        if (!args?.refresh) document.documentElement.dataset.remoteStarts =
          String(Number(document.documentElement.dataset.remoteStarts || 0) + 1);
        return Promise.resolve(null);
      }
      if (command === "tv_remote_stop") {
        document.documentElement.dataset.remoteStopped = "true";
        return Promise.resolve();
      }
      if (command === "tv_remote_devices") return Promise.resolve([]);
      if (command === "tv_remote_poll") {
        if (args.playback) window.testTvPlayback = args.playback.current;
        const reply = { connection: null, approval: null, phones: [], pending, playbackId: window.testTvPlayback?.id ?? null };
        pending = null;
        return Promise.resolve(reply);
      }
      if (command === "tv_remote_finish") {
        finishPlaybackAction(args.message);
        return Promise.resolve();
      }
      if (command === "tv_remote_code") {
        if (!args.visible) {
          delete document.documentElement.dataset.testPairCode;
          return Promise.resolve(null);
        }
        const id = String(++generation);
        document.documentElement.dataset.testPairCode = id;
        return Promise.resolve({ svg: `<svg xmlns="http://www.w3.org/2000/svg"><desc>${id}</desc></svg>`, validForMs: 90_000 });
      }
      return invoke(command, args);
    };
  }, cacheFixture);
  await remote.click();
  const remoteDialog = page.getByRole("dialog", { name: "手机遥控", exact: true });
  const qr = remoteDialog.getByRole("img", { name: "手机遥控二维码" });
  const remoteSwitch = remoteDialog.getByRole("switch", { name: "允许手机遥控" });
  await remoteSwitch.waitFor({ timeout: 4000 });
  assert.equal(await remoteSwitch.getAttribute("aria-checked"), "false");
  assert.equal(await qr.isVisible(), false);
  assert.equal(await page.locator("html").getAttribute("data-remote-starts"), null);
  await remoteSwitch.click();
  await qr.waitFor({ timeout: 4000 });
  assert.equal(await remoteSwitch.getAttribute("aria-checked"), "true");
  assert.equal(await page.evaluate(() => localStorage.getItem("hghub.tvRemoteEnabled")), "true");
  await auditTvButtons(page, report, "手机遥控配对", remoteDialog);
  const firstCode = await qr.getAttribute("src");
  await page.clock.fastForward(90_000);
  await page.waitForFunction(previous => {
    const code = document.querySelector('img[alt="手机遥控二维码"]');
    return code && code.getAttribute("src") !== previous;
  }, firstCode, { timeout: 4000 });
  const secondCode = await qr.getAttribute("src");
  await press("Escape");
  await remoteDialog.waitFor({ state: "hidden" });
  await remote.getByText("已开启", { exact: true }).waitFor();
  await page.waitForFunction(() => !document.documentElement.dataset.testPairCode, undefined, { timeout: 4000 });
  await page.clock.fastForward(90_000);
  assert.equal(await page.locator("html").getAttribute("data-test-pair-code"), null);
  await remote.click();
  await qr.waitFor({ timeout: 4000 });
  assert.notEqual(await qr.getAttribute("src"), secondCode);
  assert.equal(await page.locator("html").getAttribute("data-remote-starts"), "1");
  await remoteSwitch.click();
  await remoteDialog.getByRole("switch", { name: "允许手机遥控", checked: false }).waitFor();
  await qr.waitFor({ state: "hidden" });
  assert.equal(await remoteSwitch.getAttribute("aria-checked"), "false");
  assert.equal(await page.locator("html").getAttribute("data-remote-stopped"), "true");
  assert.equal(await page.evaluate(() => localStorage.getItem("hghub.tvRemoteEnabled")), "false");
  await remoteDialog.getByRole("button", { name: "关闭", exact: true }).click();
  await page.waitForFunction(() => !document.documentElement.dataset.testPairCode, undefined, { timeout: 4000 });
  await remote.getByText("已关闭", { exact: true }).waitFor();

  await remote.click();
  await remoteSwitch.click();
  await remoteDialog.getByRole("switch", { name: "允许手机遥控", checked: true }).waitFor();
  await remoteDialog.getByRole("button", { name: "关闭", exact: true }).click();

  const code = (await readFile(join(root, "tests/fixtures/plugin-local.js"), "utf8")).replaceAll("__FIXTURE_BASE__", base);
  assert((await dispatch({ action: "import", params: { code } })).ok);
  await page.evaluate(() => window.dispatchEvent(new Event("hpp.changed")));
  await nav.getByRole("button", { name: "设置", exact: true }).click();
  await page.locator(".cinema-settings").waitFor();
  assert.equal(await nav.getByRole("button", { name: "设置", exact: true }).getAttribute("aria-current"), "page");
  const themePath = await auditTvButtons(page, report, "设置", undefined, "深色外观");
  const theme = page.getByRole("button", { name: "深色外观", exact: true });
  const dark = await theme.getAttribute("aria-pressed");
  const themeWalk = [];
  for (const step of themePath) {
    await press(step.key);
    themeWalk.push(await page.evaluate(() => {
      const control = document.activeElement;
      return (control.getAttribute("aria-label") || control.innerText || control.getAttribute("title") || control.tagName).trim();
    }));
  }
  assert.deepEqual(themeWalk, themePath.map(step => step.name));
  await focused(theme);
  await press("Enter");
  assert.notEqual(await theme.getAttribute("aria-pressed"), dark);
  await focused(theme);
  assert.deepEqual(await theme.evaluate(button => {
    const style = getComputedStyle(button);
    return [style.outlineStyle, style.filter];
  }), ["none", "brightness(1.1)"]);
  await press("Enter");
  await page.getByRole("button", { name: "打开缓存设置", exact: true }).click();
  await page.getByRole("button", { name: "刷新", exact: true }).waitFor();
  await page.getByLabel("图片缓存上限").fill("257");
  await page.getByLabel("视频数据缓存上限").fill("513");
  await auditTvButtons(page, report, "缓存设置", page.getByRole("dialog", { name: "缓存设置", exact: true }));
  await press("Escape");
  await page.getByRole("button", { name: /代理访问/ }).click();
  const proxy = page.getByRole("dialog", { name: "代理访问", exact: true });
  if ((await dispatch({ action: "proxy.get", params: {} })).value.builtinAvailable) {
    await proxy.getByRole("button", { name: "内置代理", exact: true }).click();
    await proxy.getByLabel("默认选路").selectOption("auto");
    await proxy.getByRole("button", { name: "添加订阅", exact: true }).click();
    assert.equal(await proxy.getByLabel("订阅地址").getAttribute("type"), "text");
    assert.equal(await proxy.locator("[data-tv-fill-private]").count(), 1);
    assert.equal(await proxy.getByRole("button", { name: "保存", exact: true }).isDisabled(), true);
    report.passed.push("TV proxy settings expose automatic routing and keep the subscription field private");
  }
  await proxy.getByRole("button", { name: "自定义", exact: true }).click();
  await auditTvButtons(page, report, "代理设置", proxy);
  await press("Escape");
  await page.getByRole("button", { name: /首页播放片源/ }).click();
  const picker = page.getByRole("dialog", { name: "选择首页片源", exact: true });
  await auditTvButtons(page, report, "首页片源设置", picker);
  await press("Escape");
  await page.getByRole("button", { name: "插件中心", exact: true }).click();
  const stacked = page.locator("[data-route-surface]");
  await stacked.getByRole("button", { name: /查看 本地虚构影院 的设置与日志/ }).waitFor();
  await auditTvButtons(page, report, "插件中心 · 已安装");
  await stacked.getByRole("button", { name: /查看 本地虚构影院 的设置与日志/ }).click();
  await stacked.getByRole("combobox", { name: "站点线路", exact: true }).waitFor();
  await auditTvButtons(page, report, "插件中心 · 插件详情");
  await stacked.getByRole("button", { name: "导入与订阅", exact: true }).click();
  await auditTvButtons(page, report, "插件中心 · 导入与订阅");
  await press("Escape");
  await press("Escape");
  await nav.getByRole("button", { name: "分类", exact: true }).click();
  const categoryCard = page.getByRole("button", { name: /分类中的虚构短剧/ });
  await categoryCard.waitFor();
  await auditTvButtons(page, report, "分类");
  const tvFilterMenuBtn = page.getByRole("button", { name: /^筛选菜单/ });
  await tvFilterMenuBtn.waitFor();
  await tvFilterMenuBtn.click();
  const tvFilterDialog = page.getByRole("dialog", { name: "筛选", exact: true });
  await tvFilterDialog.waitFor();
  await auditTvButtons(page, report, "分类 · 筛选菜单", tvFilterDialog);
  await tvFilterDialog.getByRole("button", { name: "2026", exact: true }).click();
  await page.getByRole("button", { name: /筛选后的虚构短剧/ }).waitFor();
  await press("Escape");
  await tvFilterDialog.waitFor({ state: "hidden" });
  await focused(tvFilterMenuBtn);
  await page.getByRole("button", { name: "年份：2026", exact: true }).waitFor();
  await press("ContextMenu");
  await tvFilterDialog.waitFor();
  await tvFilterDialog.getByRole("button", { name: "不限", exact: true }).first().click();
  await page.getByRole("button", { name: /分类中的虚构短剧/ }).waitFor();
  await press("Escape");
  await tvFilterDialog.waitFor({ state: "hidden" });
  await page.locator(".category-source-current").click();
  const overview = page.getByRole("dialog", { name: "全部片源", exact: true });
  await auditTvButtons(page, report, "分类 · 全部片源", overview);
  await press("Escape");
  const currentSource = page.locator(".category-source-current");
  await currentSource.focus();
  assert.deepEqual(await currentSource.evaluate(button => {
    const style = getComputedStyle(button);
    return [style.outlineStyle, style.backgroundColor !== "rgba(0, 0, 0, 0)"];
  }), ["none", true]);
  await categoryCard.focus();
  await assertCoverFocus(categoryCard, ".hpp-poster");
  assert.equal(await page.getByRole("button", { name: "推荐分区 · 本地虚构影院" }).count(), 0);
  await search.focus();
  await press("Enter");
  await page.locator(".refined-source-list").getByText("本地虚构影院", { exact: true }).waitFor();
  const searchField = page.getByRole("textbox", { name: "搜索所有插件" });
  await auditTvButtons(page, report, "搜索 · 未输入");
  await press("ArrowDown");
  await focused(searchField);
  assert.equal(await searchField.getAttribute("inputmode"), "none");
  await press("Enter");
  assert.equal(await searchField.getAttribute("inputmode"), null);
  await searchField.fill("虚构");
  await press("Enter");
  const work = page.getByRole("button", { name: /合成影像/ });
  await work.focus();
  const searchColumns = () => page.locator(".refined-results-grid").evaluate(grid => getComputedStyle(grid).gridTemplateColumns.split(" ").length);
  assert((await searchColumns()) >= 4, "TV search fits at least four posters per row");
  const tvViewport = page.viewportSize();
  for (const viewport of [{ width: 2560, height: 1440 }, { width: 3840, height: 2160 }]) {
    await page.setViewportSize(viewport);
    assert.equal(await searchColumns(), 9, `TV search poster columns at ${viewport.width}×${viewport.height}`);
    await assertCoverFocus(work, "div:first-child");
  }
  await page.setViewportSize(tvViewport);
  await assertCoverFocus(work, "div:first-child");
  await auditTvButtons(page, report, "搜索结果");
  await press("Enter");
  const detail = page.getByRole("dialog", { name: "作品详情" });
  await detail.waitFor();
  await detail.getByRole("heading", { name: "本地虚构影院", exact: true }).waitFor();
  assert.equal(await detail.getByRole("button", { name: "立即播放" }).count(), 0);
  await detail.locator(".hpp-episodes button:not(:disabled)").first().waitFor();
  await auditTvButtons(page, report, "作品详情", detail);
  await press("Escape");
  await focused(work);
  await press("Enter");
  await detail.locator(".hpp-episodes button:not(:disabled)").first().focus();
  await press("Enter");

  const player = page.locator(".mode-full");
  const pause = player.getByRole("button", { name: "暂停", exact: true });
  await page.waitForFunction(() => document.querySelector(".mode-full video")?.currentTime > 0.2);
  await focused(pause);
  await auditTvButtons(page, report, "播放器", player);
  const barLayout = await player.evaluate(root => {
    const transportButtons = [...root.querySelectorAll(".player-transport .player-control:not(.primary-play)")].map(b => Math.round(b.getBoundingClientRect().height));
    const primaryPlay = Math.round(root.querySelector(".player-transport .primary-play").getBoundingClientRect().height);
    const transportRect = root.querySelector(".player-transport").getBoundingClientRect();
    const optionsRect = root.querySelector(".player-options").getBoundingClientRect();
    return { transportButtons, primaryPlay, gapBetweenGroups: Math.round(optionsRect.left - transportRect.right) };
  });
  assert(barLayout.transportButtons.length > 0 && barLayout.transportButtons.every(h => h <= 40), `TV playback controls match PC height: ${barLayout.transportButtons}`);
  assert(barLayout.primaryPlay <= 42, `TV primary play matches PC height: ${barLayout.primaryPlay}`);
  assert(barLayout.gapBetweenGroups > 100, `TV player-options stay right-aligned away from transport: ${barLayout.gapBetweenGroups}`);

  const controlsBar = player.locator(".desktop-controls");
  const expectControlsHidden = async () => {
    await page.clock.fastForward(3000);
    await player.locator(".desktop-controls.is-hidden").waitFor({ state: "attached" });
    await page.waitForFunction(() => {
      const root = document.querySelector(".mode-full");
      const bar = root?.querySelector(".desktop-controls");
      const head = root?.querySelector(".hg-watch-heading");
      return root?.classList.contains("is-idle") && bar && head
        && getComputedStyle(bar).opacity === "0" && getComputedStyle(head).opacity === "0";
    }, undefined, { timeout: 3000 });
  };
  const expectControlsShown = async () => {
    await page.waitForFunction(() => {
      const bar = document.querySelector(".mode-full .desktop-controls");
      return bar && !bar.classList.contains("is-hidden") && Number(getComputedStyle(bar).opacity) > 0.95;
    }, undefined, { timeout: 3000 });
  };
  await expectControlsHidden();
  await press("Enter");
  await expectControlsShown();
  await pause.waitFor();

  const speed = player.getByRole("button", { name: "倍速", exact: true });
  await speed.focus();
  await press("Enter");
  const speedMenu = player.getByRole("menu");
  await speedMenu.waitFor();
  await page.clock.fastForward(3000);
  assert.equal(await controlsBar.evaluate(el => el.classList.contains("is-hidden")), false);
  await press("Escape");
  await focused(speed);
  await expectControlsHidden();
  await press("Enter");
  await expectControlsShown();

  await pause.focus();
  await press("Enter");
  await player.getByRole("button", { name: "播放", exact: true }).waitFor();
  await page.clock.fastForward(3000);
  assert.equal(await controlsBar.evaluate(el => el.classList.contains("is-hidden")), false);
  report.passed.push("TV playback controls match PC sizing, auto-hide when idle, stay visible while paused or menu-open, and wake on first key");
  const seek = player.getByRole("slider", { name: "播放进度" });
  await page.waitForFunction(() => document.querySelector(".mode-full video")?.duration > 5);
  await press("ArrowUp");
  await focused(seek);
  const beforeSeek = Number(await seek.inputValue());
  await press("Enter");
  await press("ArrowRight");
  assert(Number(await seek.inputValue()) >= beforeSeek + 4.5);
  await press("Escape");
  await focused(seek);
  assert.equal(await seek.getAttribute("data-tv-adjusting"), null);

  await speed.focus();
  await press("Enter");
  await auditTvButtons(page, report, "播放器 · 倍速", speedMenu);
  await press("Escape");
  await focused(speed);

  const episodes = player.getByRole("button", { name: "选集", exact: true });
  await episodes.focus();
  await press("Enter");
  const panel = player.getByRole("complementary", { name: "选集" });
  await panel.waitFor();
  await auditTvButtons(page, report, "播放器 · 选集", panel);
  for (const key of ["ArrowUp", "ArrowLeft", "ArrowDown", "ArrowRight"]) {
    await press(key);
    assert(await panel.evaluate(element => element.contains(document.activeElement)));
  }
  await press("Escape");
  await focused(episodes);
  await press("Enter");
  const previousSource = await player.locator("video").evaluate(element => element.currentSrc);
  await panel.getByRole("button", { name: "HLS 清单", exact: true }).focus();
  await press("Enter");
  await player.locator(".hg-watch-title").getByText(/HLS 清单/).waitFor();
  await page.waitForFunction(previous => {
    const video = document.querySelector(".mode-full video");
    return video?.currentSrc && video.currentSrc !== previous && video.currentTime > 0.2;
  }, previousSource);
  if (await panel.isVisible()) await press("Escape");
  const currentPlayback = async label => {
    const state = await page.waitForFunction(text => window.testTvPlayback?.selectable && window.testTvPlayback.episodeLabel.includes(text) && window.testTvPlayback, label, { timeout: 8000 }).catch(async cause => {
      const detail = await page.evaluate(() => ({
        playback: window.testTvPlayback && { episode: window.testTvPlayback.episodeLabel, selectable: window.testTvPlayback.selectable },
        panel: document.querySelector(".mode-full .desktop-dock-panel.is-open")?.textContent?.trim().slice(0, 60),
        playing: !!document.querySelector(".mode-full video")?.currentSrc,
      }));
      throw new Error(`Waiting for ${label}: ${JSON.stringify(detail)}`, { cause });
    });
    const playback = await state.jsonValue();
    await state.dispose();
    return playback;
  };
  const hls = await currentPlayback("HLS 清单");
  assert(hls.previous);
  const ordinary = hls.episodes.find(episode => episode.label.includes("普通视频"));
  assert(ordinary);
  const sendPlayback = action => page.evaluate(value => window.sendRemotePlaybackAction(value), action);
  assert.match(await sendPlayback({ kind: "selectEpisode", playback: hls.id, index: ordinary.index }), /切换分集/);
  await player.locator(".hg-watch-title").getByText(/普通视频/).waitFor();
  const updated = await currentPlayback("普通视频");
  assert.notEqual(updated.id, hls.id);
  assert.match(await sendPlayback({ kind: "episode", direction: "next", playback: hls.id }), /内容已变化/);
  await page.waitForFunction(() => document.querySelector(".mode-full video")?.readyState > 0);
  assert.match(await sendPlayback({ kind: "episode", direction: "next", playback: updated.id }), /切换分集/);
  await currentPlayback("HLS 清单");
  report.passed.push("TV publishes current episodes, selects the requested episode, rejects stale controls, and advances playback");
  if (voiceOnly) {
    const video = player.locator("video");
    const tvAction = async (action, expected) => assert.match(await sendPlayback(action), expected);
    await tvAction({ kind: "jumpEpisode", season: 1, episode: 1 }, /切换分集/);
    await currentPlayback("普通视频");
    await page.waitForFunction(() => document.querySelector(".mode-full video")?.seekable.length > 0);
    await tvAction({ kind: "pause" }, /暂停/);
    await tvAction({ kind: "seekTo", seconds: 2 }, /0:02/);
    await tvAction({ kind: "seek", seconds: -1 }, /0:01/);
    await tvAction({ kind: "seekTo", seconds: 0 }, /0:00/);
    await tvAction({ kind: "skipIntro" }, /跳过片头/);
    assert.equal(await video.evaluate(element => element.currentTime), 1);
    await tvAction({ kind: "skipIntro" }, /已播过片头/);
    await tvAction({ kind: "playbackStatus", query: "episode" }, /普通视频/);
    await tvAction({ kind: "playbackStatus", query: "remaining" }, /还剩 0:0[45]/);
    await tvAction({ kind: "setRate", rate: 1.5 }, /1\.5×/);
    assert.equal(await video.evaluate(element => element.playbackRate), 1.5);
    await page.waitForFunction(() => window.testTvPlayback?.rate === 1.5);
    const rateState = await currentPlayback("普通视频");
    assert.equal(rateState.rate, 1.5);
    await tvAction({ kind: "setRate", rate: 1, playback: rateState.id }, /1×/);
    assert.equal(await video.evaluate(element => element.playbackRate), 1);
    await tvAction({ kind: "setMuted", muted: true }, /静音/);
    assert.equal(await video.evaluate(element => element.muted), true);
    await tvAction({ kind: "setMuted", muted: false }, /开启声音/);
    assert.equal(await video.evaluate(element => element.muted), false);
    await tvAction({ kind: "setSubtitle", mode: "zh" }, /中文字幕/);
    assert.equal(await video.evaluate(element => Array.from(element.textTracks).find(track => track.language === "zh-Hans")?.mode), "showing");
    await tvAction({ kind: "setSubtitle", mode: "off" }, /关闭字幕/);
    assert.equal(await video.evaluate(element => Array.from(element.textTracks).some(track => track.mode === "showing")), false);
    await tvAction({ kind: "favorite" }, /本地收藏/);
    await tvAction({ kind: "favorite" }, /本地收藏/);
    await tvAction({ kind: "track" }, /本地追更/);
    const owned = (await dispatch({ action: "library.list" })).value.find(entry => entry.pluginId === "fixture.local" && entry.mediaId === "one");
    assert(owned?.favorite && owned.tracking);
    await tvAction({ kind: "jumpEpisode", season: 9, episode: 1 }, /请在电视上选集/);
    await panel.waitFor();
    await press("Escape");
    await tvAction({ kind: "restart" }, /从头播放/);
    await tvAction({ kind: "setAutoNext", enabled: true }, /开启连播/);
    await tvAction({ kind: "setAutoNext", enabled: false }, /本集播完后停止/);
    await tvAction({ kind: "seekTo", seconds: 6 }, /已跳到/);
    await page.waitForFunction(() => document.querySelector(".mode-full video")?.ended);
    await currentPlayback("普通视频");
    await tvAction({ kind: "setAutoNext", enabled: true }, /开启连播/);
    const resumed = await currentPlayback("HLS 清单");
    await press("Escape");
    await page.waitForFunction(() => window.testTvPlayback === null);
    const saved = await dispatch({ action: "library.progress.set", params: {
      pluginId: "fixture.local", mediaId: "one", playlistId: "main", episodeId: "hls", positionSec: 2, durationSec: 6,
    } });
    assert(saved.ok);
    await page.evaluate(() => window.dispatchEvent(new Event("hpp.changed")));
    await tvAction({ kind: "resumeHistory", title: resumed.title }, /正在续播/);
    await currentPlayback("HLS 清单");
    await page.waitForFunction(() => document.querySelector(".mode-full video")?.currentTime >= 1.9);
    await press("Escape");
    await page.waitForFunction(() => window.testTvPlayback === null);
    await tvAction({ kind: "resumeHistory" }, /正在续播/);
    await currentPlayback("HLS 清单");
    report.passed.push("TV voice actions select exact episodes, seek and restart, skip a marked intro, set speed and subtitles, report playback, save to the local library, stop and resume autoplay, and resume saved history");
    await page.close();
    return;
  }
  await press("Escape");
  await page.waitForFunction(() => window.testTvPlayback === null);
  await focused(work);

  const item = { id: "one", title: "合成影像 · FreeTV", cover: `${base}/cover.svg` };
  assert((await dispatch({ action: "library.put", params: { pluginId: "fixture.local", item, favorite: true } })).ok);
  assert((await dispatch({ action: "library.progress.set", params: {
    pluginId: "fixture.local", mediaId: item.id, playlistId: "main", episodeId: "progressive", positionSec: 2, durationSec: 6,
  } })).ok);
  await page.evaluate(() => window.dispatchEvent(new Event("hpp.changed")));
  await nav.getByRole("button", { name: "我的", exact: true }).click();
  const favorite = page.getByRole("button", { name: "查看作品", exact: true });
  await favorite.focus();
  await assertCoverFocus(favorite, ".hpp-poster");
  await auditTvButtons(page, report, "我的 · 收藏");
  const manageWork = page.locator(".hpp-local-entry summary");
  await manageWork.focus();
  await press("Enter");
  await page.getByRole("button", { name: "取消收藏", exact: true }).waitFor();
  await auditTvButtons(page, report, "我的 · 收藏管理");
  await manageWork.focus();
  await press("Enter");
  const history = page.getByRole("navigation", { name: "片库分栏" }).getByRole("button", { name: /^历史/ });
  await history.click();
  await page.locator(".library-history .hpp-local-entry").waitFor();
  await auditTvButtons(page, report, "我的 · 历史");
  await home.click();
  const resume = page.getByRole("button", { name: /继续观看 · 合成影像/ });
  await resume.focus();
  await assertCoverFocus(resume, ".cinema-thumb");
  await page.locator('input[aria-label="预览进度"]:enabled').waitFor();
  await auditTvButtons(page, report, "首页 · 继续观看");
  report.passed.push("TV media focus is confined to the artwork in categories, recommendations, search, favorites and resume cards");

  const category = nav.getByRole("button", { name: "分类", exact: true });
  await category.click();
  await page.getByRole("button", { name: "信息流 · 本地虚构影院", exact: true }).click();
  await stacked.locator(".cinema-feed .hg-player-ui").waitFor();
  await auditTvButtons(page, report, "信息流");
  await press("Escape");

  const extra = (await readFile(join(root, "src-tauri/crates/hpp/tests/fixtures/extra-content.js"), "utf8")).replaceAll("__FIXTURE_BASE__", base);
  assert((await dispatch({ action: "import", params: { code: extra } })).ok);
  await page.evaluate(() => window.dispatchEvent(new Event("hpp.changed")));
  await page.locator(".category-source-current").click();
  await page.getByRole("dialog", { name: "全部片源", exact: true }).getByRole("button", { name: "虚构直播图文", exact: true }).click();
  await page.getByRole("button", { name: "直播 · 虚构直播图文", exact: true }).click();
  const channel = stacked.getByRole("button", { name: /虚构频道一/ });
  await channel.waitFor();
  await auditTvButtons(page, report, "直播频道");
  await channel.click();
  await page.waitForFunction(() => document.querySelector(".cinema-live-stage video")?.currentTime > 0.5);
  await auditTvButtons(page, report, "直播播放");
  await stacked.getByRole("button", { name: "节目单", exact: true }).click();
  await stacked.getByText("虚构节目单", { exact: true }).waitFor();
  await stacked.locator(".hpp-content-settings summary").click();
  await auditTvButtons(page, report, "直播 · 播放设置");
  await press("Escape");
  await page.getByRole("button", { name: "图文 · 虚构直播图文", exact: true }).click();
  const article = stacked.getByRole("button", { name: /虚构图文正文/ });
  await article.waitFor();
  await auditTvButtons(page, report, "图文列表");
  await article.click();
  const articlePlay = stacked.getByRole("button", { name: "播放视频", exact: true });
  await articlePlay.waitFor();
  await auditTvButtons(page, report, "图文详情");
  await articlePlay.click();
  await page.waitForFunction(() => document.querySelector("[aria-label='图文视频播放器'] video")?.currentTime > 0.5);
  await auditTvButtons(page, report, "图文视频");
  await page.close();
  await testPhoneRemote({ browser, connectPage, dispatch, ui, root, report });
  assert.deepEqual(report.tvFocus.flatMap(({ surface, missing }) => missing.map(button => `${surface} / ${button}`)), []);
  report.passed.push("Android TV keyboard navigation, focus restoration, MP4 pause and seek and HLS episode selection");
}

export async function testPhoneRemote({ browser, connectPage, dispatch, ui, root, report }) {
  const fixture = await readFile(join(root, "examples/plugin-hello.js"), "utf8");
  const imported = await dispatch({ action: "import", params: { code: fixture } });
  assert(imported.ok, JSON.stringify(imported.error));
  const phone = await browser.newPage({ userAgent: androidAgent, viewport: { width: 390, height: 844 } });
  await connectPage(phone);
  await phone.goto(`${ui}tests/plugins.html`);
  const phoneNav = phone.getByRole("navigation", { name: "主导航" });
  await phoneNav.waitFor();
  assert.match(await phoneNav.getAttribute("class"), /hg-tabbar/);

  const [remoteHtml, remoteCss, remoteScript] = await Promise.all([
    readFile(join(root, "src/remote/web.html"), "utf8"),
    readFile(join(root, "src/remote/web.css"), "utf8"),
    readFile(join(root, "src/remote/web.js"), "utf8"),
  ]);
  await phone.evaluate(({ html, css }) => {
    const bridge = window.__TAURI_INTERNALS__;
    const invoke = bridge.invoke.bind(bridge);
    const tv = { id: "tv-local", name: "客厅电视", remark: "", online: true, needsApproval: false, lastConnected: 0 };
    let connected = false;
    let occupied = true;
    bridge.invoke = async (action, args) => {
      if (action !== "phone_remote") return invoke(action, args);
      switch (args.command.kind) {
        case "list": return { saved: [{ ...tv, connected }], nearby: [], smart: false, voiceEnabled: false, error: null, pending: { kind: "idle" } };
        case "connect":
          if (occupied) return { kind: "occupied", name: tv.name, takeover: "app-session" };
          connected = true;
          return { kind: "connected", id: tv.id, name: tv.name };
        case "takeover":
          if (args.command.takeover !== "app-session") throw new Error("Unexpected takeover");
          occupied = false;
          connected = true;
          return { kind: "connected", id: tv.id, name: tv.name };
        case "loadPage": return { html, css, smartCommands: false, speechEnabled: false };
        case "state": return { field: { id: "password", label: "密码", appOnly: true }, pluginTransfer: true };
        case "action": return { message: args.command.action.field === "password" ? "已填入密码。" : "操作错误。" };
        case "transferPlugins":
          window.testPhoneTransfer = args.command;
          return { message: "插件已发送，请在电视上确认导入。" };
        case "disconnect": connected = false; return;
        case "voiceModelProgress": return { state: "idle" };
        case "voiceStatus": return { status: "unavailable" };
        default: return invoke(action, args);
      }
    };
  }, { html: remoteHtml, css: remoteCss });
  await phoneNav.getByRole("button", { name: "我的", exact: true }).click();
  const libraryTabs = phone.getByRole("navigation", { name: "片库分栏" });
  assert.deepEqual(await libraryTabs.getByRole("button").allTextContents(), ["收藏", "历史", "下载", "电视"]);
  const tvTab = libraryTabs.getByRole("button", { name: "电视", exact: true });
  await tvTab.click();
  const tvs = phone.getByRole("region", { name: "我的电视", exact: true });
  await tvs.getByRole("button", { name: "扫码配对" }).waitFor();
  assert.equal(await tvTab.getAttribute("aria-pressed"), "true");
  assert.equal(await phoneNav.getByRole("button", { name: "我的", exact: true }).getAttribute("aria-current"), "page");
  assert.equal(await phone.getByRole("heading", { name: "我的", exact: true }).count(), 0);
  assert(await phoneNav.isVisible());
  assert.equal(await phone.getByRole("textbox", { name: "筛选片库作品" }).count(), 0);
  await libraryTabs.getByRole("button", { name: "历史", exact: true }).click();
  assert.equal(await tvs.count(), 0);
  await tvTab.click();
  await tvs.getByRole("button", { name: "连接", exact: true }).click();
  const takeoverPrompt = phone.getByRole("alertdialog", { name: "电视已有客户端连接" });
  await takeoverPrompt.getByRole("button", { name: "取消" }).click({ timeout: 4000 });
  await takeoverPrompt.waitFor({ state: "hidden" });
  await tvs.getByRole("button", { name: "连接", exact: true }).click();
  await takeoverPrompt.getByRole("button", { name: "断开并连接" }).click();
  const connected = phone.getByRole("region", { name: "电视遥控", exact: true });
  await connected.getByRole("group", { name: "手动遥控" }).waitFor();
  assert.equal(await phone.getByRole("button", { name: "智能服务", exact: true }).count(), 0);
  await connected.getByRole("button", { name: "语音设置", exact: true }).waitFor();
  assert.equal(await connected.getByRole("button", { name: "语音", exact: true }).count(), 0);
  await connected.getByText("导入手机插件", { exact: true }).click({ timeout: 5000 });
  const sendPlugins = connected.getByRole("button", { name: "发送插件", exact: true });
  assert(await sendPlugins.isDisabled());
  await connected.getByRole("checkbox", { name: /虚构示例/ }).check();
  await sendPlugins.click();
  await connected.getByText("插件已发送，请在电视上确认导入。", { exact: true }).waitFor();
  assert.deepEqual(await phone.evaluate(() => window.testPhoneTransfer.ids), ["example.hello"]);
  assert.equal(await connected.getByText("批量添加插件", { exact: true }).isVisible(), false);
  await connected.getByRole("button", { name: "语音设置", exact: true }).click();
  await phone.getByRole("heading", { name: "智能服务", exact: true }).waitFor();
  await phone.getByRole("button", { name: "下载模型", exact: true }).waitFor();
  assert.equal(await connected.isVisible(), false);
  await phone.getByRole("button", { name: "返回", exact: true }).click();
  await connected.getByRole("heading", { name: "客厅电视", exact: true }).waitFor();
  assert.equal(await tvTab.getAttribute("aria-pressed"), "true");
  await connected.getByText("给电视填字", { exact: true }).click();
  await connected.getByText("电视正在等待输入「密码」。", { exact: true }).waitFor();
  await connected.getByRole("textbox", { name: "文字", exact: true }).fill("fixture-secret");
  await connected.getByRole("button", { name: "发送", exact: true }).click();
  await connected.getByText("已填入密码。", { exact: true }).waitFor();
  await connected.locator(".hg-my-tvs-section-heading button").click();
  await tvs.getByRole("button", { name: "连接", exact: true }).click();
  await connected.getByText("给电视填字", { exact: true }).click();
  assert.equal(await connected.getByRole("textbox", { name: "文字", exact: true }).inputValue(), "");
  await phoneNav.getByRole("button", { name: "设置", exact: true }).click();
  await phone.locator(".cinema-settings").waitFor();
  const smartEntry = phone.getByRole("button", { name: /^智能服务/ });
  await smartEntry.getByText("已关闭", { exact: true }).waitFor();
  await smartEntry.click();
  await phone.getByRole("heading", { name: "智能服务", exact: true }).waitFor();
  await phone.getByRole("button", { name: "下载模型", exact: true }).waitFor();
  await phone.getByRole("button", { name: "返回", exact: true }).click();
  await phone.locator(".cinema-settings").waitFor();
  assert.equal(await phoneNav.getByRole("button", { name: "设置", exact: true }).getAttribute("aria-current"), "page");
  report.passed.push("Smart Services is placed in Settings while preserving TV remote navigation");

  await phone.route(`${ui}remote-test`, route => route.fulfill({ contentType: "text/html", body: remoteHtml }));
  await phone.route(`${ui}remote.css`, route => route.fulfill({ contentType: "text/css", body: remoteCss }));
  await phone.route(`${ui}remote.js`, route => route.fulfill({ contentType: "text/javascript", body: remoteScript }));
  await phone.route(`${ui}v1/redeem`, route => route.request().postDataJSON().takeover === "browser-session"
    ? route.fulfill({ json: { token: "browser-fixture" } })
    : route.fulfill({ status: 409, json: { code: "occupied", takeover: "browser-session" } }));
  let activeTarget = { id: "search", label: "搜索所有插件" };
  await phone.route(`${ui}v1/state`, route => route.fulfill({ json: { field: activeTarget } }));
  await phone.route(`${ui}v1/disconnect`, route => route.fulfill({ status: 204 }));
  let phoneAction;
  await phone.route(`${ui}v1/action`, route => {
    phoneAction = route.request().postDataJSON().action;
    return route.fulfill({ json: { message: phoneAction.kind === "search" ? "电视已开始搜索" : "已填入电视" } });
  });
  await phone.goto(`${ui}remote-test#browser-fixture`);
  await phone.getByRole("button", { name: "连接", exact: true }).click();
  await takeoverPrompt.getByRole("button", { name: "取消" }).click({ timeout: 4000 });
  await phone.getByRole("button", { name: "连接", exact: true }).click();
  await takeoverPrompt.getByRole("button", { name: "断开并连接" }).click();
  const navigation = phone.getByRole("group", { name: "手动遥控" });
  for (const name of ["上", "左", "确认", "右", "下", "返回"]) {
    const direction = navigation.getByRole("button", { name, exact: true });
    assert(await direction.evaluate(element => {
      const { x, y, width, height } = element.getBoundingClientRect();
      return width >= 44 && height >= 44 && y >= 0 && y + height <= innerHeight &&
        document.elementFromPoint(x + width / 2, y + height / 2) === element;
    }), `Remote button ${name} must have a 44px touch target on the first screen`);
  }
  assert.equal(await phone.getByRole("button", { name: /^(语音|语音设置|智能服务|智能指令)$/ }).count(), 0);
  const searchInput = phone.getByRole("searchbox", { name: "在电视上搜索" });
  assert.equal(await searchInput.isVisible(), false);
  await navigation.getByRole("button", { name: "搜索", exact: true }).click();
  await searchInput.fill("火影忍者");
  await searchInput.press("Enter");
  await phone.getByText("电视已开始搜索").waitFor();
  assert.deepEqual(phoneAction, { kind: "search", query: "火影忍者" });
  assert.equal(await phone.getByText("导入手机插件", { exact: true }).isVisible(), false);
  await phone.getByText("批量添加插件", { exact: true }).click({ timeout: 5000 });
  const batch = phone.getByRole("textbox", { name: "插件或列表地址" });
  const links = ["https://example.org/Public/A.js?name=%2F", "https://example.org/List"];
  const sendLinks = phone.getByRole("button", { name: "发送地址", exact: true });
  const addresses = ` ${links[0]}\n\n${links[1]}\n${links[0]}`;
  await batch.fill(addresses);
  assert(await sendLinks.isDisabled());
  await phone.getByRole("checkbox", { name: "这些地址可公开分享" }).check();
  await sendLinks.click();
  await phone.getByText("已填入电视", { exact: true }).waitFor();
  assert.deepEqual(phoneAction, { kind: "prepareImport", locations: links, public: true });
  const text = phone.getByRole("textbox", { name: "文字", exact: true });
  assert.equal(await text.isVisible(), false);
  await phone.getByText("给电视填字", { exact: true }).click();
  const phrase = "火影忍者：疾风传";
  await text.fill(phrase);
  const sendText = phone.getByRole("button", { name: "发送", exact: true });
  assert.equal(await sendText.isDisabled(), true);
  await phone.getByRole("checkbox", { name: "此内容可公开分享" }).check();
  await sendText.click();
  await phone.getByText("已填入电视", { exact: true }).waitFor();
  assert.deepEqual(phoneAction, { kind: "fill", field: "search", value: phrase, public: true });
  activeTarget = { id: "password", label: "密码", appOnly: true };
  await phone.getByText("「密码」请使用已配对的手机 App 填写。", { exact: true }).waitFor();
  assert.equal(await text.isDisabled(), true);
  assert.equal(await sendText.isDisabled(), true);
  await phone.getByRole("button", { name: "断开", exact: true }).click();
  const retained = phone.getByRole("textbox", { name: "填字草稿" });
  await retained.waitFor();
  assert.equal(await retained.inputValue(), phrase);
  assert.equal(await retained.evaluate(element => element.readOnly), true);
  assert.equal(await phone.getByRole("textbox", { name: "插件地址草稿" }).inputValue(), addresses);
  await phone.close();
  report.passed.push("Phone App sends selected installed plugins and fills protected fields; the browser sends public plugin addresses in one batch and retains public drafts");
}

export async function testDesktopRemoteNavigation({ browser, connectPage, dispatch, base, ui, root, report }) {
  const code = (await readFile(join(root, "tests/fixtures/plugin-local.js"), "utf8")).replaceAll("__FIXTURE_BASE__", base);
  assert((await dispatch({ action: "import", params: { code } })).ok);
  const desktop = await browser.newPage({
    userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/130.0.0.0 Safari/537.36",
    viewport: { width: 1280, height: 720 },
  });
  try {
    await connectPage(desktop);
    await desktop.addInitScript(() => {
      localStorage.setItem("hpp.desktopTvMode", "true");
    });
    await desktop.goto(`${ui}tests/plugins.html`);
    await desktop.waitForFunction(() => window.__HPP_TEST_WINDOW_COMMANDS__.includes("tv_remote_start"), undefined, { timeout: 4000 });
    await desktop.evaluate(cache => {
      const bridge = window.__TAURI_INTERNALS__;
      const invoke = bridge.invoke.bind(bridge);
      let pending = null;
      let complete;
      window.sendTestRemoteAction = action => new Promise(resolve => {
        pending = { ticket: crypto.randomUUID(), action };
        complete = resolve;
      });
      bridge.invoke = (command, args) => {
        if (command === "hpp_manage" && args.action === "cache.state") return Promise.resolve(cache);
        if (command === "model_cache") return Promise.resolve({ usedBytes: 0, busy: false });
        if (command === "tv_remote_start") return Promise.resolve(null);
        if (command === "tv_remote_devices") return Promise.resolve([]);
        if (command === "tv_remote_code") return Promise.resolve(args.visible ? {
          svg: '<svg xmlns="http://www.w3.org/2000/svg"><desc>接管二维码</desc></svg>', validForMs: 90_000,
        } : null);
        if (command === "tv_remote_poll") {
          window.testRemoteField = args.field;
          const reply = { connection: window.testRemoteConnection ?? null, approval: null, phones: [], pending };
          window.testRemoteConnectionPolled = reply.connection?.id;
          pending = null;
          return Promise.resolve(reply);
        }
        if (command === "tv_remote_finish") {
          complete(args.message);
          return Promise.resolve();
        }
        return invoke(command, args);
      };
    }, cacheFixture);

    const nav = desktop.getByRole("navigation", { name: "主导航" });
    await nav.getByRole("button", { name: "设置", exact: true }).click();
    await desktop.locator(".cinema-settings").waitFor();
    await desktop.getByRole("button", { name: /^手机遥控/ }).getByText("已开启", { exact: true }).waitFor({ timeout: 4000 });
    await desktop.evaluate(() => {
      window.testRemoteConnection = { id: "original", kind: "browser", startedAt: 1 };
    });
    await desktop.waitForFunction(() => window.testRemoteConnectionPolled === "original");
    await desktop.getByRole("button", { name: /^手机遥控/ }).click();
    const remoteDialog = desktop.getByRole("dialog", { name: "手机遥控", exact: true });
    await remoteDialog.getByText("浏览器临时连接", { exact: true }).waitFor();
    const codeImage = remoteDialog.getByRole("img", { name: "手机遥控二维码" });
    assert.equal(await codeImage.isVisible(), false);
    await remoteDialog.getByRole("button", { name: "显示二维码", exact: true }).click();
    await codeImage.waitFor({ timeout: 3000 });
    await desktop.evaluate(() => {
      window.testRemoteConnection = { id: "replacement", kind: "browser", startedAt: 1 };
    });
    await remoteDialog.waitFor({ state: "hidden", timeout: 4000 });
    report.passed.push("The TV offers a new QR code while occupied and closes the QR panel when its session is replaced");
    await nav.getByRole("button", { name: "搜索", exact: true }).click();
    await desktop.locator(".refined-source-list").getByText("本地虚构影院", { exact: true }).waitFor({ timeout: 5000 });
    await nav.getByRole("button", { name: "首页", exact: true }).click();
    const send = action => desktop.evaluate(value => window.sendTestRemoteAction(value), action);
    const links = ["https://example.org/Public/A.js?name=%2F", "https://example.org/List"];
    assert.match(await send({ kind: "prepareImport", locations: links, public: true }), /读取/);
    const received = desktop.getByRole("textbox", { name: "来源地址", exact: true });
    assert.equal(await received.inputValue(), links.join("\n"));
    const readLinks = desktop.getByRole("button", { name: "读取", exact: true });
    await readLinks.focus();
    assert.equal(await send({ kind: "confirm" }), "请在电视上确认。");
    assert.equal(await desktop.getByRole("region", { name: "读取预览" }).isVisible(), false);
    await desktop.getByRole("button", { name: "返回", exact: true }).click();

    const pluginFile = await readFile(join(root, "examples/plugin-hello.js"), "utf8");
    const preview = await dispatch({ action: "distribution.preview", params: { kind: "auto", content: pluginFile, requestId: "tv-transfer-preview" } });
    assert(preview.ok);
    assert.match(await send({ kind: "reviewPlugins", preview: preview.value }), /导入/);
    const install = desktop.getByRole("button", { name: "导入所选（1）", exact: true });
    await install.focus();
    assert.equal(await send({ kind: "confirm" }), "请在电视上确认。");
    await install.click();
    await desktop.getByRole("region", { name: "插件导入结果" }).getByText(/虚构示例 · 已安装/).waitFor();
    await desktop.getByRole("button", { name: "返回", exact: true }).click();
    report.passed.push("A remote batch opens TV distribution with exact addresses or an installed-plugin preview; reading and installing require TV confirmation");

    const remoteTarget = async (input, label) => {
      await input.focus();
      const target = await desktop.waitForFunction(expected => window.testRemoteField?.label === expected && window.testRemoteField, label, { timeout: 3000 });
      const field = await target.jsonValue();
      await target.dispose();
      return field;
    };
    const field = desktop.getByRole("textbox", { name: "搜索所有插件" });
    const searchButton = desktop.locator(".hpp-search").getByRole("button", { name: "搜索", exact: true });
    const searchMode = mode => desktop.locator(".refined-scope-segments").getByRole("button", { name: mode, exact: true });
    const localSource = desktop.getByRole("checkbox", { name: "本地虚构影院", exact: true });
    const summary = desktop.locator(".search-result-summary");
    const remoteSearch = async query => assert.equal(await send({ kind: "search", query }), "电视已接受搜索。");
    const settledInput = () => field.evaluate(input => new Promise(resolve =>
      requestAnimationFrame(() => requestAnimationFrame(() => resolve(input.value)))));

    await nav.getByRole("button", { name: "搜索", exact: true }).click();
    await searchMode("多选").click();
    for (const selected of await desktop.locator(".hpp-scope input:checked").all()) await selected.uncheck();
    await localSource.check();
    await nav.getByRole("button", { name: "首页", exact: true }).click();
    await remoteSearch("最初的遥控关键词");
    await summary.getByText("最初的遥控关键词", { exact: true }).waitFor();
    await desktop.getByRole("button", { name: "清除搜索", exact: true }).click();
    await localSource.uncheck();
    await localSource.check();
    assert.equal(await settledInput(), "", "Restoring the scope after clear must not replay the consumed remote query");
    assert.equal(await summary.count(), 0);

    await remoteSearch("新的遥控关键词");
    await summary.getByText("新的遥控关键词", { exact: true }).waitFor();
    await field.fill("手动替换关键词");
    await searchButton.click();
    await summary.getByText("手动替换关键词", { exact: true }).waitFor();
    await localSource.uncheck();
    await localSource.check();
    assert.equal(await settledInput(), "手动替换关键词");
    assert.equal(await summary.count(), 0);
    report.passed.push("Remote search consumes its initial query once, accepts a fresh remote query and respects clear or a manual replacement when sources become eligible again");

    const verifyManagerCancels = async (query, openManager) => {
      const heldSearch = Promise.withResolvers(), releaseSearch = Promise.withResolvers(), settled = Promise.withResolvers();
      let held = false;
      const ipc = "**/__hpp_test_ipc";
      const holdSearch = async route => {
        const request = route.request().postDataJSON();
        if (request.action !== "call" || request.params.method !== "search.search" || request.params.args.query !== query) {
          return route.fallback();
        }
        held = true;
        try {
          const response = await dispatch(request);
          assert(response.ok, JSON.stringify(response));
          heldSearch.resolve(request.params.requestId);
          await releaseSearch.promise;
          await route.fulfill({ json: response }).catch(() => {});
        } finally {
          settled.resolve();
        }
      };
      await desktop.route(ipc, holdSearch);
      try {
        await remoteSearch(query);
        await summary.getByText(query, { exact: true }).waitFor();
        const requestId = await heldSearch.promise;
        const [cancelledResponse] = await Promise.all([
          desktop.waitForResponse(response => {
            if (!response.url().endsWith("/__hpp_test_ipc")) return false;
            const payload = response.request().postDataJSON();
            return payload?.action === "cancel" && payload.params.requestId === requestId;
          }, { timeout: 5000 }),
          openManager(),
        ]);
        assert((await cancelledResponse.json()).ok);
      } finally {
        releaseSearch.resolve();
        if (held) await settled.promise;
        await desktop.unroute(ipc, holdSearch).catch(() => {});
      }
      await desktop.getByRole("heading", { name: "插件中心", exact: true }).waitFor();
      await desktop.getByRole("button", { name: "返回", exact: true }).click();
      assert.equal(await settledInput(), "");
      assert.equal(await summary.count(), 0);
    };
    await verifyManagerCancels("打开管理前的遥控关键词", () => desktop.locator('[data-route-surface="true"] .search-scope-manage').click());
    await verifyManagerCancels("手机发送导入前的遥控关键词", async () => {
      assert.match(await send({ kind: "prepareImport", locations: links, public: true }), /读取/);
      assert.equal(await received.inputValue(), links.join("\n"));
    });
    report.passed.push("Both opening plugin management locally and sending a remote import cancel the covered search and drop late results");
    await searchMode("全部").click();
    await send({ kind: "back" });
    await nav.getByRole("button", { name: "首页", exact: true }).click();

    assert.equal(await send({ kind: "search", query: "虚构" }), "电视已接受搜索。");
    const searchTarget = await remoteTarget(field, "搜索所有插件");
    assert.match(await send({ kind: "fill", field: searchTarget.id, value: "测试片名", public: true }), /^已填入电视/);
    assert.equal(await field.inputValue(), "测试片名");
    assert.equal(await nav.count(), 0);
    await send({ kind: "back" });
    await nav.getByRole("button", { name: "搜索", exact: true }).click();
    const searchInput = desktop.getByRole("textbox", { name: "搜索所有插件" });
    await searchInput.focus();
    await send({ kind: "move", direction: "up" });
    const focusedTab = nav.locator("button:focus");
    await focusedTab.waitFor({ timeout: 3000 });
    assert.deepEqual(await focusedTab.evaluate(button => {
      const style = getComputedStyle(button);
      return [style.outlineStyle, style.backgroundImage !== "none" || style.backgroundColor !== "rgba(0, 0, 0, 0)"];
    }), ["none", true]);

    const before = await focusedTab.getAttribute("aria-label");
    await send({ kind: "move", direction: before === "首页" ? "right" : "left" });
    assert.notEqual(await focusedTab.getAttribute("aria-label"), before);
    const destination = await focusedTab.getAttribute("aria-label");
    await send({ kind: "confirm" });
    assert.equal(await nav.getByRole("button", { name: destination, exact: true }).getAttribute("aria-current"), "page");
    report.passed.push("Desktop phone remote hides navigation on secondary search and reaches/activates top navigation from primary search");

    await nav.getByRole("button", { name: "设置", exact: true }).click();
    const theme = desktop.getByRole("button", { name: "深色外观", exact: true });
    const dark = await theme.getAttribute("aria-pressed");
    await theme.focus();
    assert.equal(await send({ kind: "confirm" }), "已确认电视焦点。");
    assert.notEqual(await theme.getAttribute("aria-pressed"), dark);
    assert(await theme.evaluate(button => {
      const style = getComputedStyle(button);
      return button === document.activeElement && style.outlineStyle === "none" && style.filter === "brightness(1.1)";
    }));
    await send({ kind: "confirm" });
    const security = desktop.getByRole("button", { name: "严格安全模式", exact: true });
    await security.focus();
    assert.equal(await send({ kind: "confirm" }), "请在电视上确认。");
    report.passed.push("Phone remote toggles appearance and leaves security settings local");
    await desktop.getByRole("button", { name: "插件中心", exact: true }).focus();
    assert.equal(await send({ kind: "confirm" }), "已确认电视焦点。");
    await desktop.getByRole("heading", { name: "插件中心", exact: true }).waitFor();
    assert.equal(await nav.count(), 0);
    report.passed.push("Desktop phone remote enters Plugin Center cleanly without top navigation");

    const importTab = desktop.getByRole("button", { name: "导入与订阅", exact: true });
    await importTab.focus();
    assert.equal(await send({ kind: "confirm" }), "已确认电视焦点。");
    const sourceAddress = desktop.getByRole("textbox", { name: "来源地址" });
    await sourceAddress.waitFor({ timeout: 3000 });
    const { id: targetId } = await remoteTarget(sourceAddress, "来源地址");
    const address = "https://example.org/TV/公开片源?value=%2F%2B";
    assert.match(await send({ kind: "fill", field: targetId, value: address, public: true }), /^已填入电视/);
    assert.equal(await sourceAddress.inputValue(), address);

    await desktop.getByRole("button", { name: "读取", exact: true }).focus();
    assert.equal(await send({ kind: "confirm" }), "请在电视上确认。");
    assert.equal(await send({ kind: "fill", field: targetId, value: "https://example.org/other", public: true }), "电视目标已变化，草稿已保留。");
    assert.equal(await sourceAddress.inputValue(), address);
    await desktop.locator("summary").filter({ hasText: "粘贴内容" }).click();
    const pasted = desktop.getByRole("textbox", { name: "来源内容" });
    const pastedTarget = await remoteTarget(pasted, "来源内容");
    const config = '{\n  "name": "中文"\n}';
    assert.match(await send({ kind: "fill", field: pastedTarget.id, value: config, public: false }), /^已填入电视/);
    assert.equal(await pasted.inputValue(), config);

    await desktop.getByRole("navigation", { name: "插件中心分栏" }).getByRole("button", { name: /^已安装/ }).click();
    await desktop.getByRole("button", { name: "WebDAV 同步" }).click();
    const password = desktop.getByLabel("坚果云第三方应用密码", { exact: true });
    const passwordTarget = await remoteTarget(password, "坚果云第三方应用密码");
    assert.equal(passwordTarget.appOnly, true);
    const fixturePassword = "Fixture%20Only";
    assert.match(await send({ kind: "fill", field: passwordTarget.id, value: fixturePassword, public: false }), /^已填入电视/);
    assert.equal(await password.inputValue(), fixturePassword);

    await desktop.getByRole("button", { name: "返回", exact: true }).click();
    await nav.getByRole("button", { name: "设置", exact: true }).click();
    await desktop.getByRole("button", { name: "打开缓存设置" }).click();
    const limit = desktop.getByRole("spinbutton", { name: "图片缓存上限" });
    const numberTarget = await remoteTarget(limit, "图片缓存上限");
    assert.match(await send({ kind: "fill", field: numberTarget.id, value: "257", public: true }), /^已填入电视/);
    assert.equal(await limit.inputValue(), "257");
    assert.equal(await send({ kind: "fill", field: numberTarget.id, value: "名称", public: true }), "电视当前需要填写数字。");
    assert.equal(await limit.inputValue(), "257");
    report.passed.push("Phone remote fills search, source URLs, multiline input, numeric settings and app-only passwords while leaving the read action local");

    await desktop.getByRole("button", { name: "关闭缓存设置", exact: true }).click();
    await nav.getByRole("button", { name: "首页", exact: true }).click();
    assert.equal(await send({ kind: "search", query: "虚构" }), "电视已接受搜索。");
    const work = desktop.getByRole("button", { name: /合成影像/ });
    await send({ kind: "move", direction: "right" });
    await work.focus();
    await assertCoverFocus(work, "div:first-child");
    report.passed.push("Desktop phone remote focuses search artwork without outlining the title");
    await work.click();
    const detail = desktop.getByRole("dialog", { name: "作品详情" });
    await detail.waitFor();
    for (const direction of ["up", "left", "down", "right"]) {
      await send({ kind: "move", direction });
      assert(await detail.evaluate(dialog => dialog.contains(document.activeElement)));
    }
    await send({ kind: "back" });
    await detail.waitFor({ state: "hidden" });
    await send({ kind: "back" });
    await nav.getByRole("button", { name: "搜索", exact: true }).click();
    await searchInput.focus();
    await send({ kind: "move", direction: "up" });
    await focusedTab.waitFor({ timeout: 3000 });
    report.passed.push("Desktop phone remote stays within an open detail dialog and can return to top navigation after closing it");

    await send({ kind: "search", query: "虚构" });
    await work.click();
    await detail.locator(".hpp-episodes button:not(:disabled)").first().focus({ timeout: 5000 });
    await send({ kind: "confirm" });
    const player = desktop.locator(".mode-full");
    await desktop.waitForFunction(() => document.querySelector(".mode-full video")?.currentTime > 0.2, undefined, { timeout: 6000 });
    await player.hover();
    const controls = player.locator(".desktop-controls.is-hidden");
    await controls.waitFor({ timeout: 5000 });
    await controls.getByRole("button", { name: "暂停", exact: true }).focus();
    await send({ kind: "move", direction: "right" });
    await desktop.waitForFunction(() => {
      const bar = document.querySelector(".mode-full .desktop-controls");
      return bar?.contains(document.activeElement) && Number(getComputedStyle(bar).opacity) > 0.95;
    }, undefined, { timeout: 3000 });
    assert.deepEqual(await controls.locator("button:focus").evaluate(button => {
      const style = getComputedStyle(button);
      return [style.outlineStyle, style.backgroundColor !== "rgba(0, 0, 0, 0)"];
    }), ["none", true]);
    report.passed.push("Desktop phone remote reveals auto-hidden playback controls when focus moves into them");

    const episodeOpener = player.getByRole("button", { name: "选集", exact: true });
    await episodeOpener.focus();
    await send({ kind: "episodes" });
    const episodes = desktop.getByRole("complementary", { name: "选集" });
    await episodes.waitFor({ timeout: 5000 });
    await episodes.getByRole("button", { name: "关闭面板" }).focus();
    await send({ kind: "back" });
    await episodes.waitFor({ state: "hidden", timeout: 3000 });
    assert(await episodeOpener.evaluate(button => document.activeElement === button), "Closing the episode panel must restore its opener immediately");
    report.passed.push("Desktop phone remote opens and closes the episode panel during playback");
  } finally {
    await desktop.close();
  }
}
