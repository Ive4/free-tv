import { openPluginCenter, openSettings } from "./frontend-navigation.mjs";
import assert from "node:assert/strict";
import { join } from "node:path";
import { readFile } from "node:fs/promises";

// Exercises the production UI against the real Rust/QuickJS test host.
export async function testFrontend({ page, browser, dispatch, base, ui, root, output, report }) {
  const ipc = "**/__hpp_test_ipc";
  const failList = route => route.request().postDataJSON().action === "list" ? route.abort() : route.fallback();
  await page.route(ipc, failList);
  const emptyHome = page.getByRole("heading", { name: "添加片源后开始观看", exact: true });
  try {
    await page.reload();
    await page.getByRole("alert").filter({ hasText: "插件列表加载失败" }).waitFor();
    assert.equal(await emptyHome.isVisible(), false);
  } finally {
    await page.unroute(ipc, failList);
  }
  await page.getByRole("button", { name: "重试", exact: true }).click();
  await emptyHome.waitFor();

  const navigation = page.getByRole("navigation", { name: "主导航", exact: true });
  assert.equal(await navigation.locator("button > .hg-icon svg").count(), 5);
  const settingsIcon = navigation.getByRole("button", { name: "设置", exact: true });
  const hoverPosition = { x: 8, y: (await settingsIcon.boundingBox()).height / 2 };
  const iconFrames = (icon = settingsIcon.locator(".hg-icon")) => icon.evaluate(async icon => {
    const frames = [];
    for (let frame = 0; frame < 18; frame++) {
      await new Promise(requestAnimationFrame);
      frames.push(Array.from(icon.querySelectorAll("svg, svg *"), element => {
        const style = getComputedStyle(element);
        return [style.transform, style.opacity, style.strokeDashoffset].join("/");
      }).join("|"));
    }
    return new Set(frames).size;
  });
  await settingsIcon.hover({ position: hoverPosition });
  assert(await iconFrames() > 1, "Hovering the button outside its icon plays the Huge animation");
  await page.mouse.move(0, 0);
  await settingsIcon.focus();
  await iconFrames();
  assert.equal(await iconFrames(), 1, "Keyboard focus keeps icons still");
  await settingsIcon.click();
  const appearanceRow = page.locator("[data-icon-trigger]").filter({ has: page.getByText("深色外观", { exact: true }) });
  const appearanceIcon = appearanceRow.locator(".hg-icon");
  assert.equal(await appearanceIcon.getAttribute("data-icon"), "Moon01Icon");
  const settingsLayout = await page.locator(".refined-settings-grid").evaluate(grid => {
    const style = getComputedStyle(grid);
    const groups = Array.from(grid.querySelectorAll(":scope > .refined-settings-group"));
    return {
      columns: style.gridTemplateColumns.split(/\s+/).filter(Boolean).length,
      masonry: grid.getAttribute("data-masonry"),
      spanned: groups.length > 0 && groups.every(el => el.style.gridRowEnd.startsWith("span ")),
    };
  });
  assert.deepEqual(settingsLayout, { columns: 3, masonry: "true", spanned: true });
  await appearanceRow.getByText("深色外观", { exact: true }).hover();
  assert(await iconFrames(appearanceIcon) > 1, "Settings icons animate when their row is hovered");
  const motionLevel = page.getByRole("combobox", { name: "界面动效", exact: true });
  await motionLevel.selectOption("off");
  await settingsIcon.hover({ position: hoverPosition });
  await iconFrames();
  assert.equal(await iconFrames(), 1, "Turning motion off keeps icons still on hover");
  await appearanceRow.getByText("深色外观", { exact: true }).hover();
  assert.equal(await iconFrames(appearanceIcon), 1, "Turning motion off also keeps settings icons still");
  await motionLevel.selectOption("medium");
  await page.mouse.move(0, 0);
  await page.emulateMedia({ reducedMotion: "reduce" });
  await settingsIcon.hover({ position: hoverPosition });
  assert.equal(await iconFrames(), 1, "System reduced motion keeps icons still on hover");
  await page.emulateMedia({ reducedMotion: "no-preference" });
  const navSize = page.getByRole("combobox", { name: "头顶菜单大小", exact: true });
  assert.equal(await navSize.inputValue(), "medium");
  const navMetrics = async () => ({
    btn: await settingsIcon.boundingBox(),
    bar: await page.locator(".hg-titlebar").boundingBox(),
  });
  const mediumNav = await navMetrics();
  await navSize.selectOption("small");
  const smallNav = await navMetrics();
  assert(smallNav.btn.height < mediumNav.btn.height && smallNav.btn.width < mediumNav.btn.width && smallNav.bar.height < mediumNav.bar.height);
  await navSize.selectOption("large");
  const largeNav = await navMetrics();
  assert(largeNav.btn.height > mediumNav.btn.height && largeNav.btn.width > mediumNav.btn.width && largeNav.bar.height > mediumNav.bar.height);
  await page.reload();
  assert.equal(await page.locator(".win-root").getAttribute("data-nav-size"), "large");
  await settingsIcon.click();
  assert.equal(await navSize.inputValue(), "large");
  await navSize.selectOption("medium");
  assert.equal(await page.locator(".win-root").getAttribute("data-nav-size"), "medium");
  assert.equal(await page.getByRole("button", { name: "返回", exact: true }).count(), 0);
  await navigation.getByRole("button", { name: "首页", exact: true }).click();
  report.passed.push("Huge icons render in navigation, animate from the whole button and respect keyboard focus, motion off and reduced motion");

  const catalogId = "fixture.startup-catalog";
  const catalog = `export const meta={id:${JSON.stringify(catalogId)},name:"分类快照夹具",version:"1.0.0",protocol:1,allowInsecureHttp:true};
    export default () => ({
      catalog:{getCategories(){return [{id:"current",label:"当前分类"}];},list({categoryId}){
        return {items:[{id:categoryId,title:categoryId==="current"?"最新分类内容":"上次的首页内容"}]};
      }},
      media:{getDetail({id}){return {id,title:"最新分类内容",playlists:[{id:"main",episodes:[{id:"one",index:1}]}]};},
        resolvePlayback(){return {streams:[{url:${JSON.stringify(base + "/clip.mp4")},format:"progressive",headers:{"X-Fixture-Token":"local-fixture"}}]};}}
    });`;
  assert((await dispatch({action:"import",params:{code:catalog}})).ok);
  assert((await dispatch({action:"call",params:{id:catalogId,method:"catalog.list",args:{categoryId:"previous",limit:20},requestId:"seed-home-preview",saveSnapshot:"home"}})).ok);
  await page.evaluate(id => localStorage.setItem("hpp.preferences", JSON.stringify({ homeMode: "single", homeIds: [id] })), catalogId);
  let releaseCategories;
  const categoriesGate = new Promise(resolve => { releaseCategories = resolve; });
  const delayCategories = async route => {
    const { action, params } = route.request().postDataJSON();
    if (action === "call" && params.id === catalogId && params.method === "catalog.getCategories") await categoriesGate;
    await route.fallback();
  };
  await page.route(ipc, delayCategories);
  try {
    await page.reload();
    const cachedTitle = page.getByRole("heading", { name: "上次的首页内容", exact: true });
    await cachedTitle.waitFor();
    assert.equal(await page.locator("video").count(), 0);
    releaseCategories();
    await cachedTitle.waitFor({ state: "hidden" });
    await page.waitForFunction(() => document.querySelector("video")?.currentTime > 0.2);
  } finally {
    releaseCategories();
    await page.unroute(ipc, delayCategories);
    assert((await dispatch({action:"remove",params:{id:catalogId}})).ok);
  }
  report.passed.push("Home shows the last public catalog preview before category refresh and plays the updated result after refresh");

  const fixture = (id, name) => `export const meta={id:${JSON.stringify(id)},name:${JSON.stringify(name)},version:"1.0.0",protocol:1,allowInsecureHttp:true,description:"原创本地影像与分类，用于界面验收",defaultHeaders:{"X-Fixture-Token":"local-fixture"}};
    export default hg=>{
      const categories=[{id:"short",label:"短剧"},{id:"animation",label:"漫剧"},{id:"travel",label:"旅行"}];
      const titles=["城市的另一面","夜色正好","向着远方出发","有风的日子","山海之间","下一站，明天","时间里的光","遇见平行宇宙"];
      const item=(i)=>({id:"film-"+i,title:titles[i%titles.length],entryEpisodeId:"episode-1",cover:${JSON.stringify(base)}+"/cover.svg?theme="+(i%4),type:"short",year:2026,badge:i%3===0?"更新至12集":undefined});
      return {
        feed:{async list({cursor}){if(cursor){if(!await hg.storage.get("retried")){await hg.storage.set("retried",true);throw new hg.PluginError("NETWORK","测试分页重试");}return {items:[item(4),item(5)],next:null};}return {items:[item(0),item(1),item(2),item(3)],next:"next"};}},
        search:{trending(){return ["城市","旅行","山海"];},search(){return {items:[item(0),item(1)],next:null};}},
        comments:{list(){return {items:[{id:"comment-1",author:{name:"本地观众"},text:"用于侧栏排版与播放连续性验收",likes:2}],next:null};}},
        catalog:{getCategories(){return categories.map(c=>({...c,filters:[{id:"year",label:"年份",options:[{id:"2026",label:"2026"}]}],sorts:[{id:"latest",label:"最新"}]}));},list({cursor,filters}){return {items:Array.from({length:8},(_,i)=>{
          const entry = item(i + (cursor ? 8 : 0));
          entry.title = (filters?.year?.length ? "筛选 · " : "") + titles[i];
          if (i === 1) delete entry.cover;
          if (i === 2) entry.cover = ${JSON.stringify(base + "/invalid-cover.jpg")};
          return entry;
        }),next:cursor?null:"more"};}},
        home:{getSections(){return {items:[{id:"recommend",title:"本周精选",layout:"row",items:[item(0),item(1)],more:true}],next:null};},listSection(){return {items:[item(0),item(1)],next:null};}},
        media:{getDetail({id}){return {...item(Number(id.split("-")[1])),playlists:[{id:"main",label:"正片",episodes:[{id:"episode-1",index:1,label:"第1集"},{id:"episode-2",index:2,label:"第2集"}]}]};},resolvePlayback(){return {streams:[{url:${JSON.stringify(base)}+"/clip.mp4",format:"progressive"}]};}}
      };
    };`;
  for (const [id,name] of [["fixture.front-a","光影放映室"],["fixture.front-b","星河剧场"]]) assert((await dispatch({action:"import",params:{code:fixture(id,name)}})).ok);
  const forms = (await readFile(join(root,"src-tauri/crates/hpp/tests/fixtures/forms.js"),"utf8")).replaceAll("__FIXTURE_BASE__",base);
  assert((await dispatch({action:"import",params:{code:forms}})).ok);

  const enterPlayback = async (p) => {
    const dialog = p.getByRole("dialog", {name:"作品详情"});
    await dialog.waitFor();
    assert.equal(await dialog.getByRole("button", { name: "立即播放" }).count(), 0);
    await dialog.locator(".hpp-episodes button:not(:disabled)").first().click();
    await p.locator(".mode-full").waitFor();
    await p.waitForFunction(()=>document.querySelector(".mode-full video")?.paused === false);
  };
  const errors=[];page.on("pageerror",e=>errors.push(e.message));
  await page.goto(ui+"tests/plugins.html");
  await page.evaluate(()=>localStorage.setItem("hpp.preferences",JSON.stringify({autoNext:false})));
  const rail=page.getByRole("navigation",{name:"主导航"});
  let releaseList, releaseFeed;
  const listGate = new Promise(resolve => { releaseList = resolve; });
  const feedGate = new Promise(resolve => { releaseFeed = resolve; });
  const delayStartup = async route => {
    const { action, params } = route.request().postDataJSON();
    if (action === "list") await listGate;
    if (action === "call" && params.method === "feed.list") await feedGate;
    await route.fallback();
  };
  await page.route(ipc, delayStartup);
  try {
    await page.reload();
    const pluginLoading = page.getByRole("status").getByText("正在加载插件…", { exact: true });
    await pluginLoading.waitFor({ timeout: 5000 });
    assert.equal(await emptyHome.isVisible(), false);
    await page.screenshot({ animations: "disabled", path: join(output, "startup-loading.png") });

    for (const name of ["搜索", "分类"]) {
      await rail.getByRole("button", { name, exact: true }).click();
      await pluginLoading.waitFor();
      assert.equal(await page.getByRole("heading", { name: "从一个插件开始", exact: true }).isVisible(), false);
    }
    await openPluginCenter(page);
    await pluginLoading.waitFor();
    assert.equal(await rail.count(), 0);
    assert.equal(await page.getByRole("heading", { name: "还没有安装插件", exact: true }).isVisible(), false);
    await page.getByRole("button", { name: "返回", exact: true }).click();
    await rail.getByRole("button", { name: "首页", exact: true }).click();

    releaseList();
    await page.getByRole("status").getByText("正在加载首页内容…", { exact: true }).waitFor();
    assert.equal(await page.getByRole("heading", { name: "暂无可播放内容", exact: true }).isVisible(), false);
  } finally {
    releaseList();
    releaseFeed();
    await page.unroute(ipc, delayStartup);
  }
  await page.waitForFunction(()=>document.querySelector("video")?.currentTime>.2);
  report.passed.push("Startup distinguishes list failure with retry, confirmed empty data, and delayed plugin list and home feed through navigation until playback is ready");
  const firstSession=await page.locator("video").getAttribute("src");
  await page.locator("video").hover();await page.mouse.wheel(0,180);
  await page.waitForFunction(src=>!!document.querySelector("video")&&document.querySelector("video").src!==src,firstSession);
  await page.getByRole("button",{name:"作品详情",exact:true}).click();
  await enterPlayback(page);
  await page.getByRole("button",{name:"暂停",exact:true}).click();
  await page.getByLabel("播放进度",{exact:true}).fill("2");
  await page.waitForFunction(()=>document.querySelector("video")?.currentTime>=1.9);
  await page.getByRole("button",{name:"倍速",exact:true}).click();
  await page.getByRole("menuitemradio",{name:"1.5x",exact:true}).click();
  assert.equal(await page.locator("video").evaluate(v=>v.playbackRate),1.5);
  await page.screenshot({animations:"disabled",path:join(output,"restored-desktop-home.png")});
  const session=await page.locator("video").getAttribute("src");
  await page.getByRole("button",{name:"选集",exact:true}).click();
  await page.locator(".desktop-dock-panel.is-open").waitFor();
  assert.equal(await page.locator("video").getAttribute("src"),session);
  await page.getByRole("complementary",{name:"选集",exact:true}).getByRole("button",{name:"关闭面板",exact:true}).scrollIntoViewIfNeeded();
  await page.screenshot({animations:"disabled",path:join(output,"restored-desktop-episodes.png")});
  assert.equal(await page.getByRole("button",{name:"分享",exact:true}).count(),0);
  await page.getByRole("button",{name:"第2集",exact:true}).click();
  await page.waitForFunction(src=>document.querySelector("video")?.src!==src,session);
  await page.getByRole("button",{name:"关闭面板",exact:true}).click();
  await page.getByRole("button",{name:"更多",exact:true}).click();
  await page.getByRole("button",{name:"评论",exact:true}).click();
  await page.getByText("用于侧栏排版与播放连续性验收",{exact:true}).waitFor();
  await page.screenshot({animations:"disabled",path:join(output,"restored-desktop-comments.png")});
  await page.getByRole("button",{name:"关闭面板",exact:true}).click();
  await page.getByRole("button",{name:"更多",exact:true}).click();
  await page.locator(".hg-more-menu").getByRole("button",{name:"本地收藏",exact:true}).click();
  await page.locator(".hg-more-menu").getByRole("button",{name:"取消本地收藏",exact:true}).waitFor();
  const quickProxy = page.locator(".hg-more-menu").getByRole("combobox",{name:"当前片源代理",exact:true});
  await quickProxy.selectOption("direct");
  await page.waitForFunction(()=>document.querySelector(".hg-more-menu select[aria-label='当前片源代理']")?.value==="direct");
  await page.locator(".hg-more-menu").getByRole("button",{name:"代理设置",exact:true}).click();
  const proxyPanel = page.getByRole("complementary",{name:"代理设置",exact:true});
  await proxyPanel.waitFor();
  const panelPluginProxy = proxyPanel.getByRole("combobox",{name:"当前片源代理",exact:true});
  assert.equal(await panelPluginProxy.inputValue(),"direct");
  await proxyPanel.getByRole("combobox",{name:"代理来源",exact:true}).waitFor();
  await proxyPanel.getByRole("combobox",{name:"默认选路",exact:true}).waitFor();
  await panelPluginProxy.selectOption("default");
  await page.waitForFunction(()=>document.querySelector(".hg-player-proxy select[aria-label='当前片源代理']")?.value==="default");
  await proxyPanel.getByRole("button",{name:"关闭面板",exact:true}).click();
  await page.getByRole("button",{name:"更多",exact:true}).click();
  await page.locator(".hg-more-menu").getByRole("button",{name:"锁定控制",exact:true}).click();
  const locked=await page.locator("video").getAttribute("src");await page.keyboard.press("ArrowDown");
  assert.equal(await page.locator("video").getAttribute("src"),locked);
  await page.getByRole("button",{name:"解锁播放控制",exact:true}).click();
  await page.getByRole("button",{name:"全屏",exact:true}).click();await page.waitForFunction(()=>!!document.fullscreenElement);
  await page.getByRole("button",{name:"退出全屏",exact:true}).click();
  await page.getByRole("button",{name:"返回",exact:true}).click();
  let releaseAssets, releaseImages;
  const assetsGate = new Promise(resolve => { releaseAssets = resolve; });
  const imageGate = new Promise(resolve => { releaseImages = resolve; });
  const delayAssets = async route => {
    if (route.request().postDataJSON()?.action === "assets.prepare") await assetsGate;
    await route.fallback();
  };
  const delayImages = async route => {
    await imageGate;
    await route.fallback();
  };
  const undecodableCover = page.waitForResponse(response => response.ok()
    && response.request().resourceType() === "image"
    && response.headers()["content-type"] === "application/octet-stream");
  await page.route(ipc, delayAssets);
  await page.route("**/hpp/**", delayImages);
  let defaultCover;
  try {
    await rail.getByRole("button",{name:"分类",exact:true}).click();
    await page.locator(".category-listing .hpp-media-card").nth(2).waitFor();
    const cards = page.locator(".category-listing .hpp-media-card");
    const missingCover = cards.nth(1).locator("img");
    assert.equal(await missingCover.count(), 1, "A card without a cover displays the built-in artwork");
    await page.waitForFunction(() => {
      const image = document.querySelectorAll(".category-listing .hpp-media-card")[1]?.querySelector("img");
      return image?.dataset.coverState === "fallback" && image.naturalWidth > 0;
    });
    defaultCover = await missingCover.evaluate(async image => {
      await image.decode();
      return image.currentSrc;
    });
    assert.equal(new URL(defaultCover).origin, new URL(page.url()).origin);

    for (const index of [0, 2]) {
      const preparingState = await cards.nth(index).locator("img").evaluate(image => {
        const rect = image.getBoundingClientRect();
        return {
          state: image.dataset.coverState,
          srcAttr: image.getAttribute("src"),
          backgroundImage: getComputedStyle(image).backgroundImage,
          width: rect.width,
          height: rect.height,
        };
      });
      assert.equal(preparingState.state, "loading");
      assert.equal(preparingState.srcAttr, null);
      assert.notEqual(preparingState.backgroundImage, "none");
      assert(preparingState.width > 0 && preparingState.height > 0);
    }

    releaseAssets();
    await page.waitForFunction(() => {
      const cards = document.querySelectorAll(".category-listing .hpp-media-card");
      return [0, 2].every(index => cards[index]?.querySelector("img")?.getAttribute("src")?.includes("/hpp/"));
    });
    for (const index of [0, 2]) {
      const fetchingState = await cards.nth(index).locator("img").evaluate(image => ({
        state: image.dataset.coverState,
        currentSrc: image.currentSrc,
        backgroundImage: getComputedStyle(image).backgroundImage,
      }));
      assert.equal(fetchingState.state, "loading");
      assert.notEqual(fetchingState.currentSrc, defaultCover);
      assert.notEqual(fetchingState.backgroundImage, "none");
    }

    releaseImages();
    await undecodableCover;
    await page.waitForFunction(() => {
      const image = document.querySelector(".category-listing .hpp-media-card img");
      return image?.dataset.coverState === "loaded" && image.naturalWidth > 0 && new URL(image.currentSrc).origin !== location.origin;
    });
    await page.waitForFunction(fallback => {
      const image = document.querySelectorAll(".category-listing .hpp-media-card")[2]?.querySelector("img");
      return image?.dataset.coverState === "fallback" && image.currentSrc === fallback && image.naturalWidth > 0;
    }, defaultCover);
  } finally {
    releaseAssets();
    releaseImages();
    await page.unroute("**/hpp/**", delayImages);
    await page.unroute(ipc, delayAssets);
  }
  report.passed.push("Category cards show the loading artwork while preparing and fetching, switch to real covers on success, and fall back to bundled artwork when missing or undecodable");
  await page.screenshot({animations:"disabled",path:join(output,"restored-desktop-category.png")});
  await page.locator(".category-listing .hpp-media-card").first().click();
  assert.equal(await page.locator("video:visible").count(),0);
  await enterPlayback(page);
  await page.waitForFunction(()=>document.querySelector(".mode-full video")?.currentTime>.2);
  assert.equal(await page.locator(".hpp-detail-layout").count(),0);
  assert.equal(await page.locator(".desktop-controls").count(),1);
  await page.getByRole("button",{name:"返回",exact:true}).click();
  await page.locator(".category-listing").first().waitFor();
  const firstCategorySource = (await page.locator(".category-source-name").textContent())?.trim();
  await page.locator(".category-source-next").click();
  await page.waitForFunction(prev => document.querySelector(".category-source-name")?.textContent?.trim() !== prev, firstCategorySource);
  const switchedCategorySource = (await page.locator(".category-source-name").textContent())?.trim();
  await page.locator(".category-listing").first().waitFor();
  const categoryButtons = page.getByRole("navigation", { name: "分类目录", exact: true }).locator("button");
  const pickedCategoryName = (await categoryButtons.count()) > 1
    ? (await categoryButtons.nth(1).textContent())?.trim()
    : null;
  if (pickedCategoryName) {
    await categoryButtons.nth(1).click();
    await page.waitForFunction(
      name => [...document.querySelectorAll(".refined-category-directory nav button")].some(btn => btn.textContent?.trim() === name && btn.getAttribute("aria-pressed") === "true"),
      pickedCategoryName,
    );
  }
  await rail.getByRole("button",{name:"搜索",exact:true}).click();
  await page.getByRole("textbox",{name:"搜索所有插件"}).waitFor();
  await rail.getByRole("button",{name:"分类",exact:true}).click();
  await page.locator(".category-listing").first().waitFor();
  assert.equal((await page.locator(".category-source-name").textContent())?.trim(), switchedCategorySource);
  if (pickedCategoryName) {
    assert.equal(await page.getByRole("navigation", { name: "分类目录", exact: true }).getByRole("button", { name: pickedCategoryName, exact: true }).getAttribute("aria-pressed"), "true");
  }
  await page.reload();
  await rail.getByRole("button",{name:"分类",exact:true}).click();
  await page.locator(".category-listing").first().waitFor();
  assert.equal((await page.locator(".category-source-name").textContent())?.trim(), switchedCategorySource);
  if (pickedCategoryName) {
    assert.equal(await page.getByRole("navigation", { name: "分类目录", exact: true }).getByRole("button", { name: pickedCategoryName, exact: true }).getAttribute("aria-pressed"), "true");
  }
  await rail.getByRole("button",{name:"搜索",exact:true}).click();
  await page.getByRole("textbox",{name:"搜索所有插件"}).fill("城市");
  await page.locator("form.hpp-search").getByRole("button",{name:"搜索",exact:true}).click();
  await page.waitForFunction(()=>document.querySelectorAll(".legacy-search-poster").length===2&&[...document.querySelectorAll(".legacy-search-poster img")].every(i=>i.naturalWidth>0));
  const desktopViewport = page.viewportSize();
  for (const viewport of [{ width: 2560, height: 1440 }, { width: 3840, height: 2160 }]) {
    await page.setViewportSize(viewport);
    const columns = await page.locator(".refined-results-grid").evaluate(grid => getComputedStyle(grid).gridTemplateColumns.split(" ").length);
    assert.equal(columns, 9, `Desktop search poster columns at ${viewport.width}×${viewport.height}`);
  }
  await page.setViewportSize(desktopViewport);
  await page.screenshot({animations:"disabled",path:join(output,"restored-search-results.png")});
  await page.getByRole("button",{name:"清除搜索",exact:true}).click();
  const history=page.getByRole("region",{name:"搜索历史"});
  await history.getByRole("button",{name:"城市",exact:true}).click();
  await page.getByRole("button",{name:"清除搜索",exact:true}).click();
  assert.equal(await history.getByRole("button",{name:"城市",exact:true}).count(),1);
  await page.reload();
  await rail.getByRole("button",{name:"搜索",exact:true}).click();
  await history.getByRole("button",{name:"城市",exact:true}).waitFor();
  await page.screenshot({animations:"disabled",path:join(output,"restored-search-history.png")});
  await history.getByRole("button",{name:"清空",exact:true}).click();
  await history.waitFor({state:"detached"});
  assert.deepEqual(await page.evaluate(()=>JSON.parse(localStorage.getItem("hpp.searchHistory"))),[]);
  await page.getByRole("textbox",{name:"搜索所有插件"}).fill("城市");
  await page.getByRole("textbox",{name:"搜索所有插件"}).press("Enter");
  await page.locator(".refined-scope-segments").getByRole("button", { name: "单选", exact: true }).click();
  await page.getByRole("textbox",{name:"搜索所有插件"}).press("Enter");
  await page.waitForFunction(()=>document.querySelectorAll(".legacy-search-poster").length===2&&[...document.querySelectorAll(".legacy-search-poster img")].every(i=>i.naturalWidth>0));
  await page.locator(".refined-scope-segments").getByRole("button", { name: "全部", exact: true }).click();
  await page.getByRole("textbox",{name:"搜索所有插件"}).press("Enter");
  await page.locator(".legacy-search-poster").filter({hasText:"2 个来源"}).first().click();
  await page.locator(".hpp-source-choice button").filter({hasText:"光影放映室"}).first().click();
  assert.equal(await page.locator("video:visible").count(),0);
  await enterPlayback(page);
  await page.waitForFunction(()=>document.querySelector(".mode-full video")?.currentTime>.2);
  assert.equal(await page.locator(".desktop-controls").count(),1);
  await page.getByRole("button",{name:"返回",exact:true}).click();
  await rail.getByRole("button", { name: "我的", exact: true }).click();
  await page.getByRole("button",{name:"查看作品",exact:true}).first().click();
  assert.equal(await page.locator("video:visible").count(),0);
  await enterPlayback(page);
  await page.waitForFunction(()=>document.querySelector(".mode-full video")?.currentTime>.2);
  await page.getByRole("button",{name:"返回",exact:true}).click();
  await page.getByRole("button",{name:/^历史(?: \(\d+\))?$/}).click();
  await page.getByRole("button",{name:"继续观看",exact:true}).first().click();
  assert.equal(await page.locator("video:visible").count(),0);
  await enterPlayback(page);
  await page.locator(".mode-full video").waitFor();
  assert.equal(await page.locator(".desktop-controls").count(),1);
  await page.getByRole("button",{name:"返回",exact:true}).click();
  await openSettings(page);
  await page.screenshot({animations:"disabled",path:join(output,"restored-desktop-settings.png")});
  await page.getByRole("button",{name:/首页播放片源/}).click();
  await page.getByRole("button",{name:"单选",exact:true}).click();
  await page.getByRole("radio",{name:/光影放映室/}).check();
  await page.getByRole("button",{name:"保存",exact:true}).click();
  await page.getByRole("button",{name:"深色外观",exact:true}).click();
  const navigationMedia = await page.context().newCDPSession(page);
  await navigationMedia.send("Emulation.setEmulatedMedia", { features: [
    { name: "prefers-reduced-transparency", value: "no-preference" },
  ] });
  const lightNavigation = await rail.evaluate(nav => ({
    ink: getComputedStyle(nav).color,
    tint: getComputedStyle(nav).backgroundColor,
    selection: getComputedStyle(nav.querySelector("[aria-current=page]")).color,
    glassReady: !!nav.querySelector(":scope > .hg-nav-backdrop[data-glass-ready] canvas"),
  }));
  assert.equal(lightNavigation.ink, "rgb(26, 26, 26)");
  assert.equal(lightNavigation.selection, "rgb(255, 255, 255)");
  assert(lightNavigation.glassReady || lightNavigation.tint === "rgba(245, 245, 245, 0.72)");
  await navigationMedia.send("Emulation.setEmulatedMedia", { features: [
    { name: "prefers-reduced-transparency", value: "reduce" },
  ] });
  assert.equal(await rail.evaluate(nav => nav.querySelector(":scope > .hg-nav-backdrop[data-glass-ready]") === null), true);
  assert.equal(await rail.evaluate(nav => getComputedStyle(nav).backgroundColor), "rgb(232, 232, 232)");
  await navigationMedia.detach();
  await rail.getByRole("button",{name:"首页",exact:true}).click();
  await page.waitForFunction(()=>document.querySelector("video")?.currentTime>.2);
  await page.getByRole("button",{name:"作品详情",exact:true}).click();
  await enterPlayback(page);
  await page.getByRole("button",{name:"选集",exact:true}).click();
  await page.getByRole("complementary",{name:"选集",exact:true}).getByRole("button",{name:"关闭面板",exact:true}).scrollIntoViewIfNeeded();
  await page.screenshot({animations:"disabled",path:join(output,"restored-desktop-light.png")});
  report.passed.push("Search poster images in aggregate/single-source results, source chooser, Enter/clear, deduplicated persistent history and history deletion verified");
  assert.deepEqual(errors,[]);
  report.passed.push("Restored desktop controls seek/speed/lock/fullscreen; episode dock preserves session; category opens detail then explicit playback with direct return; grouped settings and source selector");
  const context=await browser.newContext({viewport:{width:390,height:844},isMobile:true,hasTouch:true,userAgent:"Mozilla/5.0 (Linux; Android 15) AppleWebKit/537.36 Chrome/130.0.0.0 Mobile Safari/537.36"});
  const mobile=await context.newPage(),mobileErrors=[];mobile.on("pageerror",e=>mobileErrors.push(e.message));
  await mobile.route("**/__hpp_test_ipc",async route=>route.fulfill({contentType:"application/json",body:JSON.stringify(await dispatch(JSON.parse(route.request().postData())))}));
  await mobile.addInitScript(()=>localStorage.setItem("hpp.preferences",JSON.stringify({autoNext:false})));
  await mobile.goto(ui+"tests/plugins.html");
  await mobile.waitForFunction(()=>document.querySelector("video")?.currentTime>.2);
  const nav=mobile.locator(".hg-tabbar");assert.equal(await nav.getByRole("button").count(),5);
  assert.equal(await nav.locator("button svg").count(),5);
  assert.equal((await nav.innerText()).trim(),"");
  assert((await nav.getByRole("button").first().boundingBox()).height >= 44);
  await mobile.screenshot({animations:"disabled",path:join(output,"restored-mobile-home.png")});
  const touch=await context.newCDPSession(mobile);
  const surface = await mobile.locator(".hg-swipe-viewport:visible").boundingBox();
  const x = Math.round(surface.x + surface.width * .4);
  const y = Math.round(surface.y + surface.height * .35);
  const tap=async(x,y)=>{await touch.send("Input.dispatchTouchEvent",{type:"touchStart",touchPoints:[{x,y}]});await touch.send("Input.dispatchTouchEvent",{type:"touchEnd",touchPoints:[]});};
  await tap(x,y);await nav.waitFor({state:"detached"});
  await tap(x,y);await nav.waitFor();
  await tap(x,y);await tap(x,y);await mobile.waitForFunction(()=>document.querySelector("video")?.paused);
  await tap(x,y);await tap(x,y);await mobile.waitForFunction(()=>!document.querySelector("video")?.paused);
  await touch.send("Input.dispatchTouchEvent",{type:"touchStart",touchPoints:[{x,y}]});
  await mobile.waitForFunction(()=>document.querySelector("video")?.playbackRate===2);
  await touch.send("Input.dispatchTouchEvent",{type:"touchEnd",touchPoints:[]});
  await mobile.waitForFunction(()=>document.querySelector("video")?.playbackRate===1);
  await touch.send("Input.dispatchTouchEvent",{type:"touchStart",touchPoints:[{x,y}]});
  await mobile.waitForFunction(()=>document.querySelector("video")?.playbackRate===2);
  await touch.send("Input.dispatchTouchEvent",{type:"touchMove",touchPoints:[{x,y:y-84}]});
  await touch.send("Input.dispatchTouchEvent",{type:"touchEnd",touchPoints:[]});
  await mobile.getByRole("button",{name:/已锁定 · 点按解除/}).click();
  await mobile.waitForFunction(()=>document.querySelector("video")?.playbackRate===1);
  await touch.send("Input.dispatchTouchEvent",{type:"touchStart",touchPoints:[{x:x-40,y},{x:x+40,y}]});
  await touch.send("Input.dispatchTouchEvent",{type:"touchMove",touchPoints:[{x:x-80,y},{x:x+80,y}]});
  await touch.send("Input.dispatchTouchEvent",{type:"touchEnd",touchPoints:[]});
  await mobile.getByRole("button",{name:/还原缩放/}).click();
  const before=await mobile.locator("video").getAttribute("src");
  await touch.send("Input.dispatchTouchEvent",{type:"touchStart",touchPoints:[{x,y:y+60}]});
  await touch.send("Input.dispatchTouchEvent",{type:"touchMove",touchPoints:[{x,y}]});
  await touch.send("Input.dispatchTouchEvent",{type:"touchMove",touchPoints:[{x,y:y-100}]});
  await touch.send("Input.dispatchTouchEvent",{type:"touchEnd",touchPoints:[]});
  await mobile.waitForFunction(src=>!!document.querySelector("video")&&document.querySelector("video").src!==src,before);
  await mobile.getByRole("button",{name:"作品详情",exact:true}).click();
  await mobile.getByRole("button",{name:"第2集",exact:true}).waitFor();
  await mobile.screenshot({animations:"disabled",path:join(output,"restored-mobile-sheet.png")});
  await mobile.getByRole("button",{name:"关闭详情",exact:true}).click();
  await nav.getByRole("button",{name:"分类",exact:true}).click();await mobile.locator(".category-listing").first().waitFor();
  await mobile.waitForFunction(()=>document.querySelector(".category-listing .hpp-media-card img")?.naturalWidth>0);
  const mobileCategoryLayout = await mobile.locator(".hpp-category-page").evaluate(pageEl => {
    const dirNav = pageEl.querySelector(".refined-category-directory > nav");
    const style = dirNav ? getComputedStyle(dirNav) : null;
    return {
      visible: !!dirNav && dirNav.getBoundingClientRect().height > 0,
      flexDirection: style?.flexDirection,
      overflowX: pageEl.scrollWidth <= innerWidth,
    };
  });
  assert.deepEqual(mobileCategoryLayout, { visible: true, flexDirection: "row", overflowX: true });
  await mobile.screenshot({animations:"disabled",path:join(output,"restored-mobile-category.png")});
  await nav.getByRole("button",{name:"搜索",exact:true}).click();
  await mobile.getByRole("textbox",{name:"搜索所有插件"}).fill("旅行");
  await mobile.getByRole("textbox",{name:"搜索所有插件"}).press("Enter");
  await mobile.waitForFunction(()=>document.querySelectorAll(".legacy-search-poster").length===2&&[...document.querySelectorAll(".legacy-search-poster img")].every(i=>i.naturalWidth>0));
  const cardColumns = () => mobile.locator(".legacy-search-grid").evaluate(el=>getComputedStyle(el).gridTemplateColumns.split(" ").length);
  assert.equal(await cardColumns(),2,"Mobile search starts with a two-column poster grid");
  await mobile.getByRole("button",{name:"详细卡片",exact:true}).click();
  assert.equal(await cardColumns(),1,"Detailed cards are available in a single column on mobile");
  await mobile.getByRole("button",{name:"海报网格",exact:true}).click();
  await mobile.screenshot({animations:"disabled",path:join(output,"restored-mobile-search.png")});
  await mobile.setViewportSize({ width: 768, height: 1024 });
  const portraitColumns = await cardColumns();
  assert(portraitColumns > 2, "Tablet portrait fits more than two posters per row");
  await mobile.setViewportSize({ width: 1024, height: 768 });
  assert((await cardColumns()) > portraitColumns, "Rotating a tablet fits more posters per row");
  await mobile.getByRole("button", { name: "详细卡片", exact: true }).click();
  assert.equal(await cardColumns(), 2, "Tablet details fit two cards per row");
  await mobile.getByRole("button", { name: "海报网格", exact: true }).click();
  await mobile.setViewportSize({width:320,height:680});
  assert.equal(await cardColumns(), 2, "Narrow phones fit two posters per row");
  assert(await mobile.locator(".legacy-search-page").evaluate(e=>e.scrollWidth<=innerWidth));
  await mobile.getByRole("button",{name:"清除搜索",exact:true}).click();
  await mobile.getByRole("region",{name:"搜索历史"}).getByRole("button",{name:"旅行",exact:true}).waitFor();
  await mobile.setViewportSize({width:390,height:844});
  const settingsTab = nav.getByRole("button",{name:"设置",exact:true});
  await settingsTab.click();
  await settingsTab.click();
  const mobileNavSize = mobile.getByRole("combobox", { name: "底部菜单大小", exact: true });
  assert.equal(await mobileNavSize.inputValue(), "medium");
  const mobileMedium = await settingsTab.boundingBox();
  await mobileNavSize.selectOption("small");
  const mobileSmall = await settingsTab.boundingBox();
  assert(mobileSmall.height < mobileMedium.height && mobileSmall.width < mobileMedium.width);
  await mobileNavSize.selectOption("large");
  const mobileLarge = await settingsTab.boundingBox();
  assert(mobileLarge.height > mobileMedium.height && mobileLarge.width > mobileMedium.width);
  await mobileNavSize.selectOption("medium");
  await mobile.screenshot({animations:"disabled",path:join(output,"restored-mobile-settings.png")});
  assert.equal(await settingsTab.getAttribute("aria-current"),"page");
  await mobile.setViewportSize({width:320,height:680});assert(await mobile.locator(".legacy-settings").evaluate(e=>e.scrollWidth<=innerWidth));
  const dock = await nav.boundingBox();
  assert(dock.x >= 0 && dock.x + dock.width <= 320);
  assert((await settingsTab.boundingBox()).width >= 44);
  assert.equal(await mobile.getByRole("button",{name:"返回",exact:true}).count(),0);
  await mobile.keyboard.press("Escape");
  assert.equal(await nav.getByRole("button",{name:"搜索",exact:true}).getAttribute("aria-current"),"page");
  await nav.getByRole("button",{name:"我的",exact:true}).click();
  const libraryFilter=mobile.getByRole("textbox",{name:"筛选片库作品"});
  await libraryFilter.fill("不会命中这条测试关键词");
  await mobile.getByRole("heading",{name:"没有匹配的作品",exact:true}).waitFor();
  await mobile.getByRole("button",{name:"清除筛选",exact:true}).click();
  assert.equal(await libraryFilter.inputValue(),"");
  assert.deepEqual(mobileErrors,[]);await context.close();
  report.passed.push("Mobile search switches between poster grid and detailed cards. Library filtering handles no matches and clears on demand.");
  report.passed.push("Mobile five-icon navigation with 44px touch targets, clean-screen tap, hold 2x/release, vertical swipe, episode sheet, grouped settings and 320px overflow verified");
}
