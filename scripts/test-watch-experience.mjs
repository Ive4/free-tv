import { openPluginCenter, openSettings } from "./frontend-navigation.mjs";
import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";

// Real Rust plugin host and browser decoding: verifies the journey, not just CSS.
export async function testWatchExperience({ page, browser, dispatch, base, ui, root, report }) {
  const output = join(root, "output/playwright/watch-experience");
  await mkdir(output, { recursive: true });
  const code = `export const meta={id:"fixture.experience",name:"光影放映室",version:"1.0.0",protocol:1,allowInsecureHttp:true,defaultHeaders:{"X-Fixture-Token":"local-fixture"}};
    export default hg=>{
      const item=(i)=>({id:"film-"+i,title:["城市的另一面","山海之间","有风的日子","往期节目","分集记录"][i],entryEpisodeId:"episode-1",cover:${JSON.stringify(base)}+"/cover.svg",type:"short",year:2026,score:9.4,tags:["都市","成长","治愈"],episodeCount:79,description:"在城市与山海之间，几个年轻人重新发现生活的方向。一段关于相遇与陪伴的故事，从此刻开始。"});
      const episodes=Array.from({length:79},(_,i)=>({id:"episode-"+(i+1),index:i+1,label:"第"+(i+1)+"集",locked:i===78,lockReason:i===78?"暂不可用":undefined}));
      return {feed:{list(){return {items:[item(0),item(1),item(2)],next:null};}},
        search:{search(){return {items:[item(0)],next:null};}},
        catalog:{getCategories(){return [{id:"short",label:"短剧"}];},list(){return {items:[item(0),item(1)],next:null};}},
        home:{getSections(){return {items:[{id:"featured",title:"精选作品",layout:"row",items:[item(0),item(1)]}],next:null};}},
        media:{getDetail({id}){return {...item(Number(id.split("-")[1])),playlists:[{id:"main",label:"正片",episodes}]};},resolvePlayback({mediaId,episodeId,playlistId}){
          if(mediaId==="film-3" && (playlistId!==undefined || episodeId!=="entry-direct"))throw new Error("Direct episode identity changed");
          if(mediaId==="film-4" && (playlistId!=="main" || episodeId!=="episode-2"))throw new Error("Playlist episode identity changed");
          if(mediaId==="film-0" && episodeId==="episode-2")return {streams:[{url:${JSON.stringify(base)}+"/hls/list.m3u8",format:"hls",label:"原画"}]};
          return {streams:[{url:${JSON.stringify(base)}+"/clip.mp4",format:"progressive",label:"原画"}]};}}};};`;
  const imported = await dispatch({ action: "import", params: { code } });
  assert(imported.ok, JSON.stringify(imported));
  const errors = [];
  page.on("pageerror", e => errors.push(e.message));
  await page.evaluate(() => localStorage.setItem("hpp.preferences", JSON.stringify({ autoNext: false })));
  let releasePrepare;
  const pendingPrepare = new Promise(resolve => { releasePrepare = resolve; });
  const delayPrepare = async route => {
    if (route.request().postDataJSON().action === "media.prepare") await pendingPrepare;
    await route.fallback();
  };
  const ipc = "**/__hpp_test_ipc";
  await page.route(ipc, delayPrepare);
  const preview = page.locator(".mode-preview");
  const preparation = preview.getByRole("status").getByText("准备播放…", { exact: true });
  try {
    await page.reload();
    await preparation.waitFor({ timeout: 5000 });
  } finally {
    releasePrepare();
    await page.unroute(ipc, delayPrepare);
  }
  await page.waitForFunction(() => document.querySelector("video")?.currentTime > .2);
  await preparation.waitFor({ state: "hidden" });
  const buffering = preview.getByRole("status").getByText("正在缓冲…", { exact: true });
  const video = preview.locator("video");
  await video.dispatchEvent("waiting");
  await buffering.waitFor({ timeout: 3000 });
  await page.emulateMedia({ reducedMotion: "reduce" });
  const loadingDot = preview.locator(".hg-playback-loading-dots > span").first();
  assert.equal(await loadingDot.evaluate(dot => getComputedStyle(dot).animationName), "none");
  await page.emulateMedia({ reducedMotion: "no-preference" });
  await video.dispatchEvent("playing");
  await buffering.waitFor({ state: "hidden" });
  report.passed.push("Playback shows separate startup and buffering messages, respects reduced motion, and removes loading after playing");
  const shot = (p, name) => p.screenshot({ animations: "disabled", path: join(output, name + ".png") });
  const button = (p, name) => p.getByRole("button", { name, exact: true });
  const details = p => p.getByRole("dialog", { name: "作品详情" });
  const start = async p => {
    assert.equal(await details(p).getByRole("button", { name: "立即播放" }).count(), 0);
    assert.equal(await details(p).locator("footer").count(), 0);
    await details(p).locator(".hpp-episodes button:not(:disabled)").first().click();
    await p.locator(".mode-full").waitFor();
    await p.waitForFunction(() => document.querySelector(".mode-full video") && !document.querySelector(".mode-full video").paused);
  };
  assert.equal(await page.locator(".desktop-controls").count(), 0, "preview has no full controller");
  const canvas = await page.locator(".win-main").boundingBox();
  for (const selector of [".hg-preview-footer", ".hg-preview-actions", ".hg-preview-heading"]) {
    const r = await page.locator(selector).boundingBox();
    assert(r.x >= canvas.x && r.y >= canvas.y && r.x+r.width <= canvas.x+canvas.width+1 && r.y+r.height <= canvas.y+canvas.height+1, selector+" remains in canvas");
  }
  await shot(page, "desktop-home");
  const fullAction=button(page,"播放正片");
  assert.equal(await fullAction.innerText(),"","primary play action is icon only");
  const previewUrl=await page.locator(".mode-preview video").getAttribute("src");
  await fullAction.click();
  await page.locator(".mode-full video").waitFor();
  assert.equal(await page.locator(".mode-full video").getAttribute("src"),previewUrl);
  await button(page,"返回").click();
  for (const [id,title,episodeId,playlistId] of [["film-3","往期节目","entry-direct",undefined],["film-4","分集记录","episode-2","main"]]) {
    const pluginId="fixture.experience";
    assert((await dispatch({action:"library.put",params:{pluginId,item:{id,title}}})).ok);
    assert((await dispatch({action:"library.progress.set",params:{pluginId,mediaId:id,episodeId,playlistId,positionSec:2,durationSec:6}})).ok);
    await page.evaluate(() => window.dispatchEvent(new Event("hpp.changed")));
    await button(page,"继续观看 · "+title).click();
    await page.waitForFunction(()=>document.querySelector(".mode-full video")?.currentTime>=2);
    assert.equal(await page.locator("dialog[open]").count(),0,"history card resumes without a detail gate");
    await button(page,"返回").click();
  }
  report.passed.push("Icon-only preview action preserves the session, home history resumes both direct-feed and playlist episode identities at the saved time");
  const src = await page.locator("video").getAttribute("src");
  await page.locator("video").click();
  await page.waitForFunction(() => document.querySelector("video").paused);
  await button(page, "作品详情").click();
  await details(page).getByRole("button", { name: "第1集", exact: true }).waitFor();
  await page.waitForFunction(() => document.querySelector("video").paused);
  await button(details(page), "51–79").click();
  assert(await button(details(page), "第79集").isDisabled());
  await button(details(page), "1–50").click();
  await shot(page, "desktop-detail");
  await button(details(page), "关闭详情").click();
  assert(await page.locator("video").evaluate(v => v.paused), "closing details preserves an intentional preview pause");
  await button(page, "作品详情").click();
  await start(page);
  assert.equal(await page.locator("video").getAttribute("src"), src, "preview session survives entry to full playback");
  await page.locator(".win-titlebar").waitFor({state:"detached"});
  const full = await page.locator(".win-main").boundingBox();
  assert.deepEqual(full, { x: 0, y: 0, width: 1180, height: 820 });
  await page.locator("video").hover();
  const shortcuts = page.locator(".desktop-control-row");
  await page.evaluate(()=>window.__HPP_TEST_WINDOW_COMMANDS__.splice(0));
  await page.locator(".hg-watch-title h1").click();
  await page.locator(".hg-watch-title p").click();
  assert.equal(await page.evaluate(()=>window.__HPP_TEST_WINDOW_COMMANDS__.filter(c=>c.endsWith("start_dragging")).length),2,"title and subtitle both drag exactly once");
  for (const label of ["锁定播放控制", "本地收藏", "取消本地收藏"]) { if(label.includes("收藏"))continue; assert(await button(shortcuts,label).isVisible()); }
  assert.equal(await button(shortcuts, "画中画").count(), 0);
  await button(page,"窗口置顶").click(); await button(page,"取消窗口置顶").waitFor();
  await button(page,"取消窗口置顶").click();
  assert.equal(await page.evaluate(()=>window.__HPP_TEST_WINDOW_COMMANDS__.filter(c=>c.endsWith("start_dragging")).length),2,"window action buttons do not drag");
  await shot(page, "desktop-playing");
  const seek = page.getByRole("slider", { name: "播放进度", exact: true });
  const seekPreview = page.locator(".desktop-seek-preview");
  const previewFrame = seekPreview.locator("canvas");
  const mainVideo = page.locator(".mode-full video");
  await mainVideo.evaluate(v => {
    v.currentTime = .2;
    v.addEventListener("seeked", () => v.dataset.seekCount = "0", { once: true });
  });
  await page.waitForFunction(() => document.querySelector(".mode-full video")?.dataset.seekCount === "0");
  await mainVideo.evaluate(v => v.addEventListener("seeking", () => v.dataset.seekCount = String(Number(v.dataset.seekCount) + 1)));
  const seekBounds = await seek.boundingBox();
  await seek.hover({ position: { x: Math.round(seekBounds.width * .75), y: 10 } });
  await previewFrame.waitFor({ timeout: 5000 });
  assert.equal(await seekPreview.innerText(), "00:04");
  const laterFrame = await previewFrame.evaluate(canvas => canvas.toDataURL());
  assert.equal(await mainVideo.getAttribute("data-seek-count"), "0", "hover leaves playback position alone");
  assert.equal(await mainVideo.evaluate(v => v.paused), false, "hover keeps playback running");
  await seek.hover({ position: { x: 1, y: 10 } });
  await previewFrame.waitFor({ timeout: 5000 });
  assert.equal(await seekPreview.innerText(), "00:00");
  assert.notEqual(await previewFrame.evaluate(canvas => canvas.toDataURL()), laterFrame, "different times show different frames");
  const card = await seekPreview.boundingBox();
  assert(card.x >= seekBounds.x - 1, "preview stays within the bar at its left edge");
  await mainVideo.hover();
  await seekPreview.waitFor({ state: "detached" });
  await seek.click({ position: { x: Math.round(seekBounds.width * .5), y: 10 } });
  await page.waitForFunction(() => {
    const v = document.querySelector(".mode-full video");
    return v?.dataset.seekCount !== "0" && !v?.seeking && v?.currentTime >= 2.9;
  });
  assert.equal(await mainVideo.getAttribute("data-seek-count"), "1", "click commits one seek");
  assert.equal(await seek.evaluate(el => document.activeElement === el), false, "pointer seek must not focus the progress bar");
  await button(page, "更多").click();
  await button(page, "画质与线路").click();
  await button(page.getByRole("complementary", { name: "画质与线路", exact: true }), "刷新").waitFor();
  await page.keyboard.press("Escape");
  assert.equal(await page.locator(".mode-full").count(), 1, "Escape closes menu first");
  await page.locator("video").hover();
  await button(page, "更多").click();
  await shot(page, "desktop-more");
  assert.equal(await button(page.locator(".hg-more-menu"), "画中画").count(), 0);
  await button(page.locator(".hg-more-menu"), "锁定控制").click();
  await button(page, "解锁播放控制").click();
  await button(page, "选集").click();
  await button(page, "第2集").click();
  await page.waitForFunction(old => document.querySelector("video")?.getAttribute("src") !== old, src);
  await page.keyboard.press("Escape");
  await seek.hover({ position: { x: Math.round(seekBounds.width * .7), y: 10 } });
  await previewFrame.waitFor({ timeout: 5000 });
  assert.equal(await seekPreview.innerText(), "00:04");
  await mainVideo.hover();
  await seekPreview.waitFor({ state: "detached" });
  report.passed.push("Mouse hover shows MP4 and HLS seek frames while playback continues; clicking still seeks once");
  await page.locator("video").hover();
  await button(page, "全屏").click();
  await page.waitForFunction(() => !!document.fullscreenElement);
  await button(page, "退出全屏").click();
  await page.waitForFunction(() => !document.fullscreenElement);
  await seek.click({ position: { x: Math.round(seekBounds.width * .5), y: 10 } });
  assert.equal(await seek.evaluate(el => document.activeElement === el), false, "pointer seek leaves no focus on seek bar");
  await page.keyboard.press("Escape");
  await page.locator(".mode-preview").waitFor();
  assert.equal(await details(page).count(), 0, "exit returns directly to home");
  const previewSeek = page.getByRole("slider", { name: "预览进度", exact: true });
  await previewSeek.focus();
  assert.equal(await previewSeek.evaluate(el => el.matches(":focus-visible") && getComputedStyle(el).outlineStyle === "none"), true, "preview seek bar never uses an outline");
  await page.keyboard.press("Escape");
  assert.equal(await previewSeek.evaluate(el => document.activeElement === el), false, "Escape blurs top-level preview seek bar");
  await page.getByRole("navigation", { name: "主导航" }).getByRole("button", { name: "分类", exact: true }).click();
  await page.locator(".category-listing .hpp-media-card").first().click();
  await details(page).waitFor();
  assert.equal(await page.locator("video:visible").count(), 0, "category opens details without autoplay");
  assert(await page.locator(".mode-preview video").evaluate(v => v.paused), "retained homepage video pauses while browsing");
  assert(await page.locator(".category-listing").count() > 0, "origin remains mounted behind detail");
  await start(page);
  await button(page, "暂停").focus();
  await page.keyboard.press("Shift+Tab");
  assert.equal(await seek.evaluate(el => document.activeElement === el && el.matches(":focus-visible")), true, "Shift+Tab moves keyboard focus onto the seek bar");
  await page.waitForFunction(() => {
    const box = document.querySelector(".mode-full .desktop-seek");
    const track = box?.querySelector(".desktop-seek-track");
    const thumb = box?.querySelector(".desktop-seek-thumb");
    return !!track && !!thumb && parseFloat(getComputedStyle(track).height) >= 6 && Number(getComputedStyle(thumb).opacity) > 0.9;
  }, undefined, { timeout: 2000 });
  const seekFocusStyle = await page.locator(".mode-full .desktop-seek").evaluate(box => {
    const input = box.querySelector("input");
    const track = box.querySelector(".desktop-seek-track");
    const thumb = box.querySelector(".desktop-seek-thumb");
    return {
      inputOutline: getComputedStyle(input).outlineStyle,
      trackOutline: getComputedStyle(track).outlineStyle,
      trackHeight: parseFloat(getComputedStyle(track).height),
      thumbOpacity: Number(getComputedStyle(thumb).opacity),
    };
  });
  assert.equal(seekFocusStyle.inputOutline, "none", "seek input never renders a focus outline");
  assert.equal(seekFocusStyle.trackOutline, "none", "seek track never renders a blue focus outline");
  assert(seekFocusStyle.trackHeight >= 6, `focused seek track expands (${seekFocusStyle.trackHeight})`);
  assert(seekFocusStyle.thumbOpacity > 0.9, `focused seek thumb becomes visible (${seekFocusStyle.thumbOpacity})`);
  await page.keyboard.press("Escape");
  await page.locator(".category-listing").first().waitFor();
  await page.getByRole("navigation", { name: "主导航" }).getByRole("button", { name: "搜索", exact: true }).click();
  await page.getByRole("textbox", { name: "搜索所有插件" }).fill("城市");
  await page.getByRole("textbox", { name: "搜索所有插件" }).press("Enter");
  await page.locator(".legacy-search-poster").first().click();
  await details(page).waitFor();
  assert.equal(await page.locator("video:visible").count(), 0, "search opens details without autoplay");
  await button(details(page), "本地收藏").click();
  await button(details(page), "取消本地收藏").waitFor();
  assert.equal(await details(page).locator(".hg-detail-heading button").count(), 3);
  await button(details(page), "追更这部作品").click();
  await button(details(page), "取消追更").waitFor();
  await button(details(page), "取消追更").click();
  await button(details(page), "追更这部作品").waitFor();
  await button(details(page), "关闭详情").click();
  await page.getByRole("navigation", { name: "主导航" }).getByRole("button", { name: "我的", exact: true }).click();
  await button(page, "查看作品").first().click();
  await details(page).waitFor();
  assert.equal(await page.locator("video:visible").count(), 0, "favorites opens details");
  await button(details(page), "关闭详情").click();
  await page.getByRole("navigation", {name:"片库分栏"}).getByRole("button", {name:/^历史/}).click();
  await button(page, "继续观看").first().click();
  await details(page).waitFor();
  assert.equal(await page.locator("video:visible").count(), 0, "history opens details");
  await button(details(page), "关闭详情").click();
  await openSettings(page);
  await page.getByRole("button",{name:/代理访问/}).click();
  const proxyDialog=page.getByRole("dialog",{name:"代理访问"});
  await button(proxyDialog,"自定义").click();
  const proxyAddress = proxyDialog.getByLabel("代理地址", { exact: true });
  assert.equal(await proxyAddress.getAttribute("type"), "text");
  await proxyAddress.fill("http://127.0.0.1:1");
  await proxyDialog.getByLabel("默认选路", { exact: true }).selectOption("direct");
  await button(proxyDialog,"保存").click();
  await proxyDialog.waitFor({ state: "hidden" });
  await page.getByRole("button",{name:/代理访问/}).click();
  assert.equal(await proxyDialog.getByLabel("代理地址",{exact:true}).inputValue(),"http://127.0.0.1:1");
  assert.equal(await proxyDialog.getByLabel("默认选路", { exact: true }).inputValue(), "direct");
  await button(proxyDialog,"关闭代理设置").click();
  const { source, policy, url } = (await dispatch({action:"proxy.get",params:{}})).value;
  assert.deepEqual({ source, policy, url }, {
    source: "custom", policy: "direct", url: "http://127.0.0.1:1",
  });
  await openPluginCenter(page);
  await page.getByRole("button", { name: "查看 光影放映室 的设置与日志", exact: true }).click();
  const pluginProxy = page.getByRole("combobox", { name: "代理访问", exact: true });
  await pluginProxy.getByRole("option", { name: "跟随应用（直连）", exact: true }).waitFor({ state: "attached" });
  await pluginProxy.selectOption("proxy");
  await page.getByText("设置已保存", { exact: true }).waitFor();
  assert.equal((await dispatch({action:"list",params:{}})).value.find(p => p.meta.id === "fixture.experience").proxyMode,"proxy");
  await pluginProxy.selectOption("default");
  await page.getByText("设置已保存", { exact: true }).waitFor();
  report.passed.push("Proxy UI keeps the custom address with defaults off and saves a plugin override");
  report.passed.push("Desktop: preview confined to canvas; detail gates category/search/favorites/history; same session handoff; full-window playback; menu/lock/episode/fullscreen; direct return restores shell");

  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, userAgent: "Mozilla/5.0 (Linux; Android 15) AppleWebKit/537.36 Chrome/130.0.0.0 Mobile Safari/537.36" });
  const mobile = await context.newPage();
  mobile.on("pageerror", e => errors.push(e.message));
  await mobile.route("**/__hpp_test_ipc", async route => route.fulfill({ contentType: "application/json", body: JSON.stringify(await dispatch(JSON.parse(route.request().postData()))) }));
  await mobile.addInitScript(() => { localStorage.setItem("hpp.preferences", JSON.stringify({ autoNext: false })); localStorage.setItem("hpp.theme", JSON.stringify("light")); });
  await mobile.goto(ui + "tests/plugins.html");
  await mobile.waitForFunction(() => document.querySelector("video")?.currentTime > .2);
  await shot(mobile, "mobile-home");
  await button(mobile, "作品详情").click();
  await button(details(mobile), "第1集").waitFor();
  await shot(mobile, "mobile-detail-light");
  await start(mobile);
  await mobile.locator(".hg-tabbar").waitFor({state:"detached"});
  await shot(mobile, "mobile-playing");
  const mobilePlayer = mobile.locator(".mode-full");
  assert(await button(mobilePlayer, "上一集").and(mobile.locator("button:disabled")).isVisible(), "First episode keeps the previous episode button visible and disabled");
  await button(mobilePlayer, "下一集").tap();
  await mobilePlayer.locator(".hg-watch-title").getByText(/第2集/).waitFor();
  await mobile.waitForFunction(() => document.querySelector(".mode-full video")?.currentTime > .2);
  await button(mobile, "更多").click();
  const playbackMenu = mobile.getByRole("dialog", { name: "更多播放选项", exact: true });
  await playbackMenu.getByLabel("播放速度", { exact: true }).selectOption("1.5");
  assert.equal(await mobile.locator("video").evaluate(v => v.playbackRate), 1.5);
  await shot(mobile, "mobile-more");
  await button(mobile, "关闭面板").click();
  await button(mobile, "锁定播放控制").click();
  await button(mobile, "解锁播放控制").click();
  await button(mobile, "全屏").click();
  await mobile.waitForFunction(()=>window.__HPP_TEST_WINDOW_COMMANDS__.includes("orientation:true"));
  await mobile.setViewportSize({width:844,height:390});
  const immersivePlayer = mobile.locator(".fs-immersive");
  assert((await dispatch({ action: "library.progress.set", params: {
    pluginId: "fixture.experience", mediaId: "film-0", playlistId: "main", episodeId: "episode-1", positionSec: 5.8, durationSec: 6, completed: true,
  } })).ok);
  await button(immersivePlayer, "上一集").tap();
  await button(immersivePlayer, "下一集").and(mobile.locator("button:enabled")).waitFor();
  await mobile.waitForFunction(() => {
    const video = document.querySelector(".fs-immersive video");
    return video && video.currentTime > .2 && video.currentTime < 2 && !video.ended;
  });
  await shot(mobile, "mobile-fullscreen-playing");
  await button(mobile, "退出全屏").click();
  await mobile.waitForFunction(()=>window.__HPP_TEST_WINDOW_COMMANDS__.includes("orientation:false"));
  await mobile.setViewportSize({width:390,height:844});
  await mobilePlayer.locator(".hg-watch-title").getByText(/第1集/).waitFor();
  await button(mobile, "返回").click();
  await mobile.locator(".hg-tabbar").waitFor();
  await button(mobile.locator(".hg-tabbar"), "分类").click();
  await mobile.locator(".category-listing .hpp-media-card").first().click();
  await details(mobile).waitFor();
  assert.equal(await mobile.locator("video:visible").count(), 0);
  assert(await mobile.locator(".mode-preview video").evaluate(v => v.paused));
  await button(details(mobile), "关闭详情").click();
  await mobile.locator(".category-listing").first().waitFor();
  await context.close();
  assert.deepEqual(errors, []);
  report.passed.push("Mobile: direct episode navigation in portrait and fullscreen, first-episode disabled state, themed bottom detail sheet, speed/menu/lock, and category detail gate");
}
