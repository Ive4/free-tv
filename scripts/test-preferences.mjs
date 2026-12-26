import { openPluginCenter, openSettings, installedTab } from "./frontend-navigation.mjs";
import assert from 'node:assert/strict';
import http from 'node:http';
import net from 'node:net';
import { join } from 'node:path';

export async function testPreferences({page,browser,dispatch,base,ui,output,report}) {
  const item={id:'same',title:'可配置封面',type:'movie'};
  const code=`export const meta={id:'fixture.preferences',name:'偏好测试源',version:'1.0.0',protocol:1,allowInsecureHttp:true,defaultHeaders:{'X-Fixture-Token':'local-fixture'}};export default()=>{
    const items=Array.from({length:12},(_,i)=>({id:'item-'+i,title:'测试作品 '+i,type:'movie',cover:${JSON.stringify(base)}+'/cover.svg'}));
    return {search:{search({query}){return {items:[{...items[0],title:query}]}}},feed:{list(){return {items:items.slice(0,1)}}},catalog:{getCategories(){return [{id:'all',label:'全部作品'}]},list(){return {items}}},media:{getDetail({id}){return {id,title:'测试作品',playlists:[{id:'main',episodes:[{id:'episode',index:1}]}]}},resolvePlayback(){return {streams:[{url:${JSON.stringify(base)}+'/clip.mp4',format:'progressive'}]}}}};};`;
  const imported=await dispatch({action:'import',params:{code}});assert(imported.ok,JSON.stringify(imported));
  await page.reload();
  const calls=[], errors=[];
  page.on('pageerror',e=>errors.push(e.message));
  page.on('request',r=>{if(r.url().endsWith('/__hpp_test_ipc'))calls.push(JSON.parse(r.postData()));});
  const rail=page.getByRole('navigation',{name:'主导航'});
  const settings=()=>openSettings(page);
  const categoryCards='.hpp-category-page .category-listing .hpp-cards';
  await settings();
  if ((await dispatch({ action: "proxy.get", params: {} })).value.builtinAvailable) {
    const links = Buffer.from("trojan://fixture@127.0.0.1:9?sni=edge.test#main").toString("base64");
    await page.evaluate(data => { window.__HPP_TEST_PROXY_YAML__ = data; }, links);
    const openProxy = () => page.getByRole("button", { name: /代理访问/ }).click();
    const dialog = page.getByRole("dialog", { name: "代理访问", exact: true });
    await openProxy();
    await dialog.getByRole("button", { name: "内置代理", exact: true }).click();
    await dialog.getByRole("button", { name: "导入文件", exact: true }).click();
    await dialog.getByLabel("GLOBAL 节点", { exact: true }).selectOption("main");
    await dialog.getByLabel("默认选路", { exact: true }).selectOption("auto");
    await dialog.getByRole("button", { name: "保存", exact: true }).click();
    await dialog.waitFor({ state: "detached" });
    await page.reload();
    await settings();
    await openProxy();
    await dialog.getByRole("button", { name: "内置代理", exact: true, pressed: true }).waitFor();
    assert.equal(await dialog.getByLabel("默认选路", { exact: true }).inputValue(), "auto");
    assert.equal(await dialog.getByLabel("GLOBAL 节点", { exact: true }).inputValue(), "main");
    await dialog.getByRole("button", { name: "添加订阅", exact: true }).click();
    const subscriptionAddress = dialog.getByRole("textbox", { name: "订阅地址", exact: true });
    assert.equal(await subscriptionAddress.count(), 1, "The subscription address is a visible text field");
    await subscriptionAddress.fill(`${base}/proxy.yaml`);
    await dialog.getByRole("button", { name: "导入", exact: true }).click();
    await dialog.getByRole("alert").filter({ hasText: "代理订阅必须使用 HTTPS" }).waitFor();
    assert.equal((await dispatch({ action: "proxy.get", params: {} })).value.profile.nodes.GLOBAL, "main");
    await dialog.getByRole("button", { name: "取消", exact: true }).click();
    await dialog.getByRole("button", { name: "移除配置", exact: true }).click();
    await dialog.getByRole("button", { name: "移除", exact: true }).click();
    assert.equal((await dispatch({ action: "proxy.get", params: {} })).value.profile.nodes.GLOBAL, "main");
    await dialog.getByRole("button", { name: "保存", exact: true }).click();
    await dialog.waitFor({ state: "detached" });
    const removed = await dispatch({ action: "proxy.get", params: {} });
    assert.equal(removed.value.profile, null);
    assert.equal(removed.value.source, "system");
    assert.equal(removed.value.policy, "auto");

    const closedListener = net.createServer();
    await new Promise(resolve => closedListener.listen(0, "127.0.0.1", resolve));
    const closedPort = closedListener.address().port;
    await new Promise(resolve => closedListener.close(resolve));

    const connectProxy = http.createServer();
    connectProxy.on("connect", (req, clientSocket, head) => {
      const targetUrl = new URL(`http://${req.url}`);
      const upstream = net.connect(Number(targetUrl.port), targetUrl.hostname, () => {
        clientSocket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
        if (head.length) upstream.write(head);
        upstream.pipe(clientSocket);
        clientSocket.pipe(upstream);
      });
      const closeBoth = () => {
        upstream.destroy();
        clientSocket.destroy();
      };
      upstream.on("error", closeBoth);
      clientSocket.on("error", closeBoth);
    });
    await new Promise(resolve => connectProxy.listen(0, "127.0.0.1", resolve));
    try {
      const proxyPort = connectProxy.address().port;
      const yaml = [
        "mode: rule",
        "proxies:",
        `  - { name: Good, type: http, server: 127.0.0.1, port: ${proxyPort} }`,
        `  - { name: Broken, type: http, server: 127.0.0.1, port: ${closedPort} }`,
        "proxy-groups:",
        `  - { name: Proxy, type: fallback, url: ${base}/, proxies: [Good, Broken] }`,
        "rules: [ 'MATCH,Proxy' ]",
      ].join("\n");
      await page.evaluate(data => { window.__HPP_TEST_PROXY_YAML__ = data; }, yaml);
      await openProxy();
      await dialog.getByRole("button", { name: "内置代理", exact: true }).click();
      await dialog.getByRole("button", { name: "导入文件", exact: true }).click();
      await dialog.getByLabel("Proxy 节点", { exact: true }).waitFor();
      await dialog.getByRole("button", { name: "测试节点", exact: true }).click();
      const goodItem = dialog.locator(".hg-proxy-node-item").filter({ hasText: "Good" });
      const brokenItem = dialog.locator(".hg-proxy-node-item").filter({ hasText: "Broken" });
      await goodItem.filter({ hasText: /\d+\s*ms/ }).waitFor({ timeout: 10000 });
      await brokenItem.and(dialog.locator('[data-state="fail"]')).waitFor({ timeout: 10000 });
      await dialog.getByRole("button", { name: /仅看可用/ }).click();
      assert.equal(await brokenItem.count(), 0);
      assert.equal(await goodItem.count(), 1);
      await goodItem.click();
      assert.equal(await dialog.getByLabel("Proxy 节点", { exact: true }).inputValue(), "Good");
      await page.keyboard.press("Escape");
      await dialog.waitFor({ state: "detached" });
    } finally {
      await new Promise(resolve => connectProxy.close(resolve));
      await dispatch({ action: "proxy.set", params: { source: "system", policy: "auto", removeProfile: true } });
    }

    await openPluginCenter(page);
    await installedTab(page);
    await page.getByRole("button", { name: "查看 偏好测试源 的设置与日志", exact: true }).click();
    const pluginPolicy = page.getByRole("combobox", { name: "代理访问", exact: true });
    assert.equal(await pluginPolicy.inputValue(), "default");
    for (const mode of ["direct", "proxy", "auto", "default"]) {
      await Promise.all([
        page.waitForResponse(response => response.url().endsWith("/__hpp_test_ipc")
          && response.request().postDataJSON().action === "proxy.plugin.set" && response.status() === 200),
        pluginPolicy.selectOption(mode),
      ]);
      const list = await dispatch({ action: "list", params: {} });
      assert.equal(list.value.find(plugin => plugin.meta.id === "fixture.preferences").proxyMode, mode);
    }
    await page.getByRole("button", { name: "返回", exact: true }).click();
    report.passed.push("Proxy settings import Base64 node links, preserve the saved profile on failed import, and remove it only on save. Fixed nodes, automatic routing, and plugin overrides persist.");
  }
  const tvModeOff = page.getByRole('button', { name: '电视模式', exact: true, pressed: false });
  const tvModeOn = page.getByRole('button', { name: '电视模式', exact: true, pressed: true });
  await tvModeOff.click();
  await page.waitForFunction(() => window.__HPP_TEST_WINDOW_COMMANDS__.includes('tv_remote_start'));
  await tvModeOn.click();
  await tvModeOff.waitFor({ timeout: 3000 });
  await page.getByRole('button', { name: '打开缓存设置' }).click();
  const cacheDialog = page.getByRole('dialog', { name: '缓存设置', exact: true });
  const cache = cacheDialog.getByRole('region', { name: '缓存设置' });
  const images = cache.getByRole('spinbutton', { name: '图片缓存上限' });
  const video = cache.getByRole('spinbutton', { name: '视频数据缓存上限' });
  await images.waitFor();
  await cache.getByRole('heading', { name: '字幕缓存', exact: true }).waitFor();
  await cache.getByRole('heading', { name: '离线下载', exact: true }).waitFor();
  assert.equal((await dispatch({ action: 'cache.state', params: {} })).value.downloads.usedBytes, 0);
  await cache.getByRole('button', { name: '清理字幕缓存', exact: true }).waitFor();
  assert.equal(await cache.getByRole('button', { name: '清理离线下载', exact: true }).count(), 0);
  const imagesLimit = await images.inputValue();
  const videoLimit = await video.inputValue();
  await images.fill('0');
  await cache.getByRole('button', { name: '保存', exact: true }).first().click();
  await cache.getByRole('status').filter({ hasText: '图片缓存上限已保存' }).waitFor();
  assert.equal((await dispatch({ action: 'cache.state', params: {} })).value.images.limitMb, 0);
  assert.equal(await video.inputValue(), videoLimit);
  await images.fill(imagesLimit);
  await cache.getByRole('button', { name: '保存', exact: true }).first().click();
  await cache.getByRole('status').filter({ hasText: '图片缓存上限已保存' }).waitFor();
  await cache.getByRole('button', { name: '关闭缓存设置' }).click();
  await cacheDialog.waitFor({ state: 'detached' });
  await page.getByRole('button', { name: '打开缓存设置' }).click();
  await cacheDialog.waitFor();
  await page.keyboard.press('Escape');
  await cacheDialog.waitFor({ state: 'detached' });
  assert(await page.getByRole('button', { name: '打开缓存设置' }).evaluate(button => button === document.activeElement));
  const startupMute = page.getByRole('button', { name: '启动时静音', exact: true });
  assert.equal(await startupMute.getAttribute('aria-pressed'), 'false');
  await startupMute.click();
  const rememberWindow = page.getByRole('button', { name: '记住窗口位置和大小', exact: true });
  assert.equal(await rememberWindow.getAttribute('aria-pressed'), 'false');
  await rememberWindow.click();
  await page.locator('button[aria-label="记住窗口位置和大小"][aria-pressed="true"]').waitFor();
  await page.getByLabel('启动后打开',{exact:true}).selectOption('category');
  await page.getByLabel('每行卡片数',{exact:true}).selectOption('5');
  await page.getByRole('button',{name:'首页自动播放',exact:true}).click();
  await page.getByRole('button',{name:/首页播放片源/}).click();
  await page.getByRole('button',{name:'全选',exact:true}).click();
  await page.getByRole('button',{name:'保存',exact:true}).click();
  await page.screenshot({path:join(output,'preferences-settings.png')});
  await page.getByRole('button',{name:'首页自动播放',exact:true}).click();
  calls.length=0;
  await page.reload();
  await page.locator(categoryCards).locator('.hpp-media-card').first().waitFor();
  assert.equal(await page.locator('video').count(),0);
  assert.deepEqual(calls.filter(c=>c.params?.method==='feed.list'||c.action==='media.prepare').map(c=>c.action), [],
    'non-home startup does not request homepage media');
  await settings();
  await tvModeOff.waitFor({ timeout: 3000 });
  assert.equal(await page.evaluate(() => localStorage.getItem('hpp.desktopTvMode')), 'false');
  assert.equal(await startupMute.getAttribute('aria-pressed'), 'true');
  await startupMute.click();
  assert.equal(await rememberWindow.getAttribute('aria-pressed'), 'true');
  await rememberWindow.click();
  await page.locator('button[aria-label="记住窗口位置和大小"][aria-pressed="false"]').waitFor();
  await page.getByRole('button',{name:'首页自动播放',exact:true}).click();
  await rail.getByRole('button',{name:'分类',exact:true}).click();
  await page.locator(categoryCards).locator('.hpp-poster img').first().waitFor();
  const grid=await page.locator(categoryCards).evaluate(el=>({columns:getComputedStyle(el).gridTemplateColumns.split(' ').length,width:el.getBoundingClientRect().width,card:el.firstElementChild.getBoundingClientRect().width,poster:el.querySelector('.hpp-poster').getBoundingClientRect().width}));
  assert.equal(grid.columns,5);assert(Math.abs(grid.card-grid.poster)<1);assert(Math.abs(grid.card-(grid.width-56)/5)<1);
  await page.screenshot({path:join(output,'preferences-grid.png')});
  await page.setViewportSize({width:3840,height:1400});
  assert((await page.locator('.hpp-cards .hpp-media-card').first().boundingBox()).width<=220.1);
  await page.setViewportSize({width:1180,height:820});
  await page.reload();
  await rail.getByRole('button',{name:'首页',exact:true}).click();
  await page.getByRole('button',{name:'开始首页播放',exact:true}).waitFor();
  assert(!calls.some(c=>c.params?.method==='feed.list'||c.action==='media.prepare'));
  await page.getByRole('button',{name:'开始首页播放',exact:true}).click();
  await page.waitForFunction(()=>document.querySelector('video')?.currentTime>.1);
  assert.equal(await page.locator('video:visible').evaluate(video => video.muted), false);
  assert(calls.some(c=>c.params?.method==='feed.list'));
  await settings();
  await page.getByRole('button',{name:/首页播放片源/}).click();
  await page.getByRole('button',{name:'清空',exact:true}).click();
  await page.getByRole('button',{name:'保存',exact:true}).click();
  await page.getByRole('button',{name:'首页自动播放',exact:true}).click();
  await page.getByLabel('启动后打开',{exact:true}).selectOption('home');
  calls.length=0;await page.reload();
  await page.getByRole('button',{name:'选择片源',exact:true}).waitFor();
  assert.equal(await page.locator('video').count(),0);
  assert(!calls.some(c=>c.params?.method==='feed.list'||c.action==='media.prepare'));
  assert.deepEqual(await page.evaluate(()=>JSON.parse(localStorage.getItem('hpp.preferences')).homeIds),[]);
  for(const pluginId of ['fixture.preferences','fixture.other']) {
    assert((await dispatch({action:'library.put',params:{pluginId,item,favorite:true,tracking:true}})).ok);
    assert((await dispatch({action:'library.progress.set',params:{pluginId,mediaId:item.id,episodeId:'episode',positionSec:12}})).ok);
  }
  await page.reload();await rail.getByRole("button", { name: "我的", exact: true }).click();
  await page.getByRole('button',{name:/^历史/}).click();
  await page.getByRole('button',{name:'选择',exact:true}).click();
  const selected=page.locator('.library-history .hpp-local-entry').filter({hasText:'偏好测试源'}).filter({hasText:'可配置封面'});
  await selected.getByRole('checkbox').check();
  await page.screenshot({path:join(output,'preferences-history.png')});
  page.once('dialog',d=>d.accept());await page.getByRole('button',{name:'删除 (1)',exact:true}).click();
  await selected.waitFor({state:'detached'});
  const a=(await dispatch({action:'library.get',params:{pluginId:'fixture.preferences',mediaId:'same'}})).value;
  const b=(await dispatch({action:'library.get',params:{pluginId:'fixture.other',mediaId:'same'}})).value;
  assert(!a.lastProgress);assert(a.favorite&&a.tracking);assert(b.lastProgress);assert(b.favorite&&b.tracking);
  await settings();await page.getByLabel('启动后打开',{exact:true}).selectOption('profile');await page.reload();await page.locator('.hpp-library-page').waitFor();
  await settings();await page.getByLabel('启动后打开',{exact:true}).selectOption('search');await page.reload();await page.getByRole('textbox',{name:'搜索所有插件'}).waitFor();

  const submitSearch = async (query) => {
    await page.getByRole('textbox', { name: '搜索所有插件' }).fill(query);
    await page.locator('.hpp-search').getByRole('button', { name: '搜索', exact: true }).click();
    await page.locator('.legacy-search-poster').getByText(query, { exact: true }).waitFor();
  };
  await submitSearch('缓存验证甲');
  await submitSearch('缓存验证乙');
  await submitSearch('缓存验证甲');
  assert.equal(calls.filter(call => call.action === 'call' && call.params?.method === 'search.search' && call.params.args.query === '缓存验证甲').length, 1);
  const context=await browser.newContext({viewport:{width:390,height:844},isMobile:true,hasTouch:true,userAgent:'Mozilla/5.0 (Linux; Android 12) AppleWebKit/537.36 Chrome/130.0.0.0 Mobile Safari/537.36'});
  const mobile=await context.newPage();mobile.on('pageerror',e=>errors.push(e.message));
  await mobile.route('**/__hpp_test_ipc',async route=>route.fulfill({contentType:'application/json',body:JSON.stringify(await dispatch(JSON.parse(route.request().postData())))}));
  await mobile.addInitScript(()=>{localStorage.setItem('hpp.startPage','"category"');localStorage.setItem('hpp.cardColumns','4')});
  await mobile.goto(ui+'tests/plugins.html');
  await mobile.locator(categoryCards).locator('.hpp-media-card').first().waitFor();
  const mobileSizes=await mobile.locator(categoryCards).evaluate(el=>({width:el.clientWidth,card:el.firstElementChild.getBoundingClientRect().width}));
  assert(Math.abs(mobileSizes.card-(mobileSizes.width-42)/4)<1);
  await mobile.screenshot({path:join(output,'preferences-mobile.png')});
  await mobile.locator('.hg-tabbar').getByRole('button',{name:'我的',exact:true}).click();
  await mobile.getByRole('button',{name:'历史',exact:true}).click();
  await mobile.getByRole('button',{name:'选择',exact:true}).click();
  await mobile.getByRole('checkbox').first().check();
  await mobile.screenshot({path:join(output,'preferences-mobile-history.png')});
  const trackingPlugin = `export const meta={id:"fixture.tracking",name:"追更测试源",version:"1.0.0",protocol:1};
    export default () => ({media:{getDetail({id}) {
      return {id,title:id+" 追更测试",episodeCount:11,playlists:[{id:"main",episodes:[
        {id:"opaque:watched",index:10},
        {id:"opaque:new",index:11,airDate:id==="B"?1700000002000:1700000001000},
        {id:"opaque:locked",index:12,locked:true},
      ]}]};
    },resolvePlayback(){return {streams:[{url:"${base}/clip.mp4",format:"progressive"}]};}}});`;
  assert((await dispatch({action:"import",params:{code:trackingPlugin}})).ok);
  for (const id of ["B","A","C"]) {
    const episodes=[{id:"opaque:watched",index:10,label:"第 10 集"}];
    if (id==="C") episodes.push({id:"opaque:new",index:11,label:"第 11 集"});
    assert((await dispatch({action:"library.tracking.sync",params:{pluginId:"fixture.tracking",item:{id,title:id+" 追更测试"},playlistId:"main",enable:true,episodes}})).ok);
  }
  await mobile.reload();
  await mobile.locator('.hg-tabbar').getByRole('button',{name:'我的',exact:true}).click();
  const heading = mobile.getByRole("heading",{name:"收藏与追更",exact:true});
  await heading.waitFor();
  const box = await heading.boundingBox();
  const touch = await context.newCDPSession(mobile);
  for (const [type, distance] of [["touchStart",0],["touchMove",24],["touchMove",100],["touchEnd",null]]) {
    await touch.send("Input.dispatchTouchEvent",{type,touchPoints:distance===null?[]:[{x:box.x+10,y:box.y+4+distance}]});
  }
  await mobile.getByRole("status").filter({hasText:"2 部作品有变化"}).waitFor();
  const titles = mobile.locator(".hpp-local-library h3").filter({hasText:"追更测试"});
  assert.deepEqual(await titles.allTextContents(),["B 追更测试","A 追更测试","C 追更测试"]);
  assert.equal(await mobile.locator(".library-update-badge").getByText("更新至第 11 集",{exact:true}).count(),2);
  await mobile.getByLabel("收藏排序",{exact:true}).selectOption("title");
  assert.deepEqual(await titles.allTextContents(),["A 追更测试","B 追更测试","C 追更测试"]);
  await touch.detach();
  await context.close();
  report.passed.push("Mobile pull refresh checks actual playable episodes, marks only new source entries, and sorts them by release time");
  assert.deepEqual(errors,[]);
  report.passed.push('Preferences: persisted startup destinations, gated homepage autoplay, empty source selection, 4/5-column desktop/mobile layouts and width cap, selected history deletion preserving favorites and other sources');
}
