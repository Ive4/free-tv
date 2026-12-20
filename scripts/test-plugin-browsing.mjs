import { selectCategorySource } from "./frontend-navigation.mjs";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import http from "node:http";
import net from "node:net";
import { join } from "node:path";

const sourcePage = strip => strip.evaluate(nav => {
  const bounds = nav.getBoundingClientRect();
  const center = (bounds.left + bounds.right) / 2;
  const visible = Array.from(nav.querySelectorAll("button"), button => ({ button, box: button.getBoundingClientRect() }))
    .filter(({ box }) => box.left >= bounds.left - 1 && box.right <= bounds.right + 1)
    .sort((a, b) => Math.abs(a.box.x + a.box.width / 2 - center) - Math.abs(b.box.x + b.box.width / 2 - center));
  return { position: nav.scrollLeft, middle: visible[0].button.title, selected: nav.querySelector('[aria-pressed="true"]').title };
});

export async function testPluginBrowsing({ page, dispatch, root, output, report, rail }) {
  const template = await readFile(join(root, "src-tauri/crates/hpp/tests/fixtures/browsing.js"), "utf8");
  const ids = ["fixture.browse-a", "fixture.browse-b"], names = ["分页影院甲", "分页影院乙"];
  for (let i = 1; i <= 18; i++) {
    const suffix = String(i).padStart(2, "0");
    ids.push("fixture.browse-strip-" + suffix);
    names.push("分类切换验证片源 " + suffix);
  }
  const call = async (id, actionId = "inspect") => {
    const r = await dispatch({ action: "call", params: { id, method: "ui.submit", args: { actionId, values: {} }, requestId: crypto.randomUUID() } });
    assert(r.ok, JSON.stringify(r)); return JSON.parse(r.value.message);
  };
  for (let i = 0; i < ids.length; i++) {
    const result = await dispatch({ action: "import", params: { code: template.replaceAll("__PLUGIN_ID__", ids[i]).replaceAll("__PLUGIN_NAME__", names[i]) } });
    assert(result.ok && result.value.status === "ready", JSON.stringify(result));
  }
  await page.reload();
  await rail.getByRole("button", { name: "分类", exact: true }).click();
  await page.getByRole("button", { name: /分页影院甲 · 分类默认 · 0/ }).waitFor();
  const sourceRegion = page.getByRole("region", { name: "分类片源", exact: true });
  const currentSource = sourceRegion.locator(".category-source-current");
  assert.equal(await page.locator(".refined-category-sidebar").getByRole("heading").count(), 0, "Sidebar omits redundant category headings");
  assert.equal(await sourceRegion.getByRole("button", { name: "展开全部片源", exact: true }).count(), 0, "Sidebar omits redundant expand button");
  assert.equal(await sourceRegion.locator(".category-source-name").innerText(), names[0]);
  assert.equal(await sourceRegion.getByRole("button", { name: names[1], exact: true }).count(), 0, "Only the active source is displayed inline");
  const prevSource = sourceRegion.getByRole("button", { name: "上一个片源", exact: true });
  const nextSource = sourceRegion.getByRole("button", { name: "下一个片源", exact: true });
  assert.equal((await prevSource.innerText()).trim(), "", "The previous control is icon-only");
  assert.equal((await nextSource.innerText()).trim(), "", "The next control is icon-only");
  assert(await prevSource.isDisabled());
  await nextSource.click();
  await page.getByRole("button", { name: /分页影院乙 · 分类默认 · 0/ }).waitFor();
  assert.equal(await sourceRegion.locator(".category-source-name").innerText(), names[1]);
  assert(!(await prevSource.isDisabled()));
  await prevSource.click();
  await page.getByRole("button", { name: /分页影院甲 · 分类默认 · 0/ }).waitFor();
  assert.equal(await sourceRegion.locator(".category-source-name").innerText(), names[0]);
  assert(await prevSource.isDisabled());

  await currentSource.click();
  const overview = page.getByRole("dialog", { name: "全部片源", exact: true });
  await overview.getByRole("button", { name: names.at(-1), exact: true }).click();
  await overview.waitFor({ state: "hidden" });
  await page.getByRole("button", { name: new RegExp(`${names.at(-1)} · 分类默认 · 0`) }).waitFor();
  assert(await nextSource.isDisabled());

  const middle = names[7];
  await selectCategorySource(page, middle);
  assert.equal(await sourceRegion.locator(".category-source-name").innerText(), middle);
  const previous = page.getByRole("button", { name: "上一页片源", exact: true });
  const next = page.getByRole("button", { name: "下一页片源", exact: true });

  await selectCategorySource(page,names[0]);
  await page.getByRole("button", { name: /分页影院甲 · 分类默认 · 0/ }).waitFor();
  const scrollToBottom = async () => { await page.locator(".hpp-media-card:visible, .legacy-search-poster:visible").first().waitFor(); await page.locator(".hpp-more:visible").last().scrollIntoViewIfNeeded(); };
  await scrollToBottom();
  await page.getByRole("alert").filter({ hasText: "虚构下一页失败" }).waitFor();
  assert.equal(await page.locator(".hpp-media-card:visible").count(), 18, "Failed append retains the first page");
  await page.getByRole("button", { name: "重试", exact: true }).click();
  await page.getByRole("button", { name: /分页影院甲 · 分类默认 · 21/ }).waitFor();
  await scrollToBottom();
  await page.getByRole("alert").filter({ hasText: "重复分页游标" }).waitFor();
  assert.equal(await page.locator(".hpp-media-card:visible").count(), 23, "All pages deduplicate IDs");
  const catalogCalls = (await call(ids[0])).filter(c => c.method === "catalog.list");
  assert(catalogCalls.every(c => c.args.categoryId === "short"), "Browsing loads only the selected category");
  assert.equal(catalogCalls.filter(c => c.args.cursor === "opaque:second").length, 2);
  assert.equal(catalogCalls.filter(c => c.args.cursor === "opaque:third").length, 1);
  await page.getByLabel("分类排序", { exact: true }).selectOption("slow");
  await page.getByLabel("分类排序", { exact: true }).selectOption("fast");
  await page.getByRole("button", { name: /分类fast · 0/ }).waitFor();
  assert.equal(await page.getByRole("button", { name: /分类slow/ }).count(), 0);
  assert.equal(await page.getByRole("button", { name: "2026", exact: true }).count(), 0, "Filter options stay collapsed in a single row until opened");
  await page.getByRole("button", { name: "年份：不限", exact: true }).click();
  const yearDialog = page.getByRole("dialog", { name: "年份", exact: true });
  await yearDialog.getByRole("button", { name: "2026", exact: true }).click();
  await yearDialog.waitFor({ state: "hidden" });
  await page.getByRole("button", { name: "年份：2026", exact: true }).waitFor();
  await page.getByRole("button", { name: /分类fast2026 · 0/ }).waitFor();
  assert.equal(await page.getByRole("button", { name: /分类fast · / }).count(), 0, "Filter starts a separate cursor chain");
  const categorySearchLayout = await page.evaluate(() => {
    const picker = document.querySelector(".category-source-picker")?.getBoundingClientRect();
    const searchForm = document.querySelector(".category-plugin-search")?.getBoundingClientRect();
    const dir = document.querySelector(".refined-category-directory")?.getBoundingClientRect();
    const sidebar = document.querySelector(".refined-category-sidebar")?.getBoundingClientRect();
    return !!picker && !!searchForm && !!dir && !!sidebar
      && picker.bottom <= searchForm.top + 1
      && searchForm.bottom <= dir.top + 1
      && searchForm.right <= sidebar.right + 1;
  });
  assert(categorySearchLayout, "Current-plugin search sits between source picker and category directory");
  const categorySearchInput = page.getByRole("searchbox", { name: "搜索当前插件", exact: true });
  assert.equal(await page.locator(".category-plugin-search button[type='submit']").count(), 0);
  await categorySearchInput.fill("catfilter");
  await categorySearchInput.press("Enter");
  await page.getByRole("button", { name: /分页影院甲 · 搜索catfilter · 0/ }).waitFor();
  assert.equal(await rail.getByRole("button", { name: "分类", exact: true }).getAttribute("aria-current"), "page");
  assert.equal(await rail.getByRole("button", { name: "搜索", exact: true }).getAttribute("aria-current"), null);
  assert.equal(await page.getByRole("button", { name: /分类fast2026/ }).count(), 0);
  assert.equal(await page.getByRole("navigation", { name: "分类目录" }).locator('[aria-pressed="true"]').count(), 0);
  await page.locator(".category-plugin-search").getByRole("button", { name: "清除搜索", exact: true }).click();
  await page.getByRole("button", { name: /分页影院甲 · 分类fast2026 · 0/ }).waitFor();
  assert.equal(await page.getByRole("navigation", { name: "分类目录" }).getByRole("button", { name: "分页短剧", exact: true }).getAttribute("aria-pressed"), "true");
  await categorySearchInput.fill("empty");
  await categorySearchInput.press("Enter");
  await page.locator(".category-search-listing").getByText("没有找到相关内容", { exact: true }).waitFor();
  await page.getByRole("navigation", { name: "分类目录" }).getByRole("button", { name: "其他分类", exact: true }).click();
  await page.getByRole("heading", { name: "其他分类", exact: true }).waitFor();
  assert.equal(await categorySearchInput.inputValue(), "");
  await categorySearchInput.fill("catfilter");
  await categorySearchInput.press("Enter");
  await page.getByRole("button", { name: /分页影院甲 · 搜索catfilter · 0/ }).waitFor();
  await nextSource.click();
  await page.getByRole("button", { name: /分页影院乙 · 分类默认 · 0/ }).waitFor();
  assert.equal(await categorySearchInput.inputValue(), "");
  await categorySearchInput.fill("partial");
  await categorySearchInput.press("Enter");
  await page.locator(".category-search-listing").getByText("搜索失败", { exact: true }).waitFor();
  await page.locator(".category-search-listing").getByRole("button", { name: "重试", exact: true }).waitFor();
  assert.equal(await page.getByRole("alert").count(), 0);
  await prevSource.click();
  await page.getByRole("button", { name: /分页影院甲 · 分类默认 · 0/ }).waitFor();
  await page.getByRole("navigation", { name: "分类目录" }).getByRole("button", { name: "分页短剧", exact: true }).click();
  await page.getByRole("button", { name: /分页影院甲 · 分类默认 · 0/ }).waitFor();
  const metadataCalls = (await call(ids[0])).filter(c => c.method === "catalog.getCategories").length;
  await rail.getByRole("button", { name: "搜索", exact: true }).click();
  const scopeToggle = page.getByRole("button", { name:"来源与筛选", exact:true });
  const scopePanel = page.locator(".refined-search .refined-scope");
  await scopePanel.waitFor();
  assert.equal(await page.getByRole("button", { name: "管理插件", exact: true }).count(), 1);
  const sidebar = await scopePanel.boundingBox(), results = await page.locator(".refined-search-results").boundingBox();
  assert(results.x >= sidebar.x + sidebar.width, "Desktop results sit beside the source controls");
  await scopeToggle.click();
  await scopePanel.waitFor({state:"hidden"});
  assert.equal(await page.getByRole("button", { name: "管理插件", exact: true }).count(), 1);
  await scopeToggle.click();
  await page.locator(".refined-scope-segments").getByRole("button", { name: "单选", exact: true }).click();
  await page.locator(".hpp-scope").getByRole("radio", { name: names[0], exact: true }).check();
  const search = async q => { await page.getByRole("textbox", { name: "搜索所有插件", exact: true }).fill(q); await page.locator(".hpp-search").getByRole("button", { name: "搜索", exact: true }).click(); };
  await search("slow"); await search("fast");
  await page.getByRole("button", { name: /搜索fast · 0/ }).waitFor();
  await scrollToBottom(); await page.getByRole("button", { name: "重试", exact: true }).waitFor();
  assert.equal(await page.getByRole("alert").count(), 0);
  await page.getByRole("button", { name: "重试", exact: true }).click();
  await page.getByRole("button", { name: /搜索fast · 21/ }).waitFor();
  await scrollToBottom(); await page.getByRole("button", { name: /搜索fast · 22/ }).waitFor();
  assert.equal(await page.getByRole("alert").count(), 0);
  assert.equal(await page.locator(".hpp-more:visible").count(), 0);
  assert.equal(await page.locator(".legacy-search-poster:visible").count(), 23);
  assert.equal(await page.getByRole("button", { name: /搜索slow/ }).count(), 0);
  await page.screenshot({ path: join(output, "browsing-pagination.png") });
  await page.locator(".refined-scope-segments").getByRole("button", { name: "多选", exact: true }).click();
  await page.locator(".hpp-scope").getByRole("checkbox", { name: names[1], exact: true }).check();
  const searchStrip = page.getByRole("navigation", { name: "搜索结果来源" });
  const allResults = searchStrip.getByRole("button", { name: "全部", exact: true });
  await search("empty-source");
  await searchStrip.getByTitle(names[1], { exact: true }).waitFor();
  await page.locator(".hpp-search [aria-busy=true]").waitFor({ state: "hidden" });
  assert.equal(await searchStrip.getByTitle(names[0], { exact: true }).count(), 0, "A source with no results is hidden from the result strip");
  assert.equal(await allResults.getAttribute("aria-pressed"), "true", "An empty selection falls back to all results");
  await page.getByRole("button", { name: /分页影院乙 · 搜索empty-source · 0/ }).waitFor();
  assert(await page.locator(".hpp-scope").getByRole("checkbox", { name: names[0], exact: true }).isChecked());
  await search("empty");
  await page.getByText("没有找到相关内容", { exact: true }).waitFor();
  assert.equal(await searchStrip.count(), 0, "An empty search has no result strip");
  await search("partial");
  await allResults.click();
  await page.getByRole("button", { name: `重试 ${names[1]}`, exact: true }).waitFor();
  assert.equal(await page.getByRole("alert").count(), 0);
  assert.equal(await searchStrip.getByTitle(names[1], { exact: true }).count(), 0);
  await page.getByRole("button", { name: `${names[0]} · 18`, exact: true }).click();
  await page.getByRole("button", { name: /搜索partial · 0/ }).waitFor();
  assert.equal(await next.isVisible(), false, "A short search source strip hides its arrows");
  await page.locator(".refined-scope-segments").getByRole("button", { name: "单选", exact: true }).click();
  assert.equal(await page.locator(".hpp-scope input:checked").count(), 1);
  assert(await page.locator(".hpp-scope").getByRole("radio", { name: names[0], exact: true }).isChecked());
  await page.locator(".refined-scope-segments").getByRole("button", { name: "全部", exact: true }).click();
  await search("来源分栏");
  await searchStrip.getByRole("button", { name: names.at(-1) + " · 18", exact: true }).waitFor();
  assert.equal(await allResults.getAttribute("aria-pressed"), "true");
  await next.waitFor({ timeout: 3000 });
  assert.equal((await next.innerText()).trim(), "", "Search also uses an icon-only control");
  await next.click();
  const secondSearchPage = await sourcePage(searchStrip);
  assert(secondSearchPage.position > 0);
  assert.equal(secondSearchPage.selected, secondSearchPage.middle);
  assert.notEqual(secondSearchPage.selected, "全部");
  await page.locator(".legacy-search-poster").getByText(secondSearchPage.selected + " · 搜索来源分栏 · 0", { exact: true }).waitFor();
  await next.click();
  const thirdSearchPage = await sourcePage(searchStrip);
  assert(thirdSearchPage.position > secondSearchPage.position);
  assert.equal(thirdSearchPage.selected, thirdSearchPage.middle);
  await previous.click();
  assert.deepEqual(await sourcePage(searchStrip), secondSearchPage);
  const searchTab = searchStrip.getByRole("button", { name: names[8] + " · 18", exact: true });
  await searchTab.click();
  const searchBounds = await searchStrip.boundingBox(), selectedSearchTab = await searchTab.boundingBox();
  assert(Math.abs(selectedSearchTab.x + selectedSearchTab.width / 2 - searchBounds.x - searchBounds.width / 2) <= 1);
  await allResults.click();
  assert.equal((await sourcePage(searchStrip)).position, 0);
  assert.equal((await sourcePage(searchStrip)).selected, "全部");
  await selectCategorySource(page,names[0]);
  assert.equal(await page.getByRole("button", { name: `推荐分区 · ${names[0]}`, exact: true }).count(), 0);
  await page.getByRole("button", { name: /分页影院甲 · 分类默认 · 0/ }).waitFor();
  assert.equal((await call(ids[0])).filter(c => c.method === "catalog.getCategories").length, metadataCalls, "Fulfilled category metadata is cached for the plugin revision");
  const revised = template.replaceAll("__PLUGIN_ID__", ids[0]).replaceAll("__PLUGIN_NAME__", names[0]).replace("分页短剧", "修订后的分类");
  await page.evaluate(async code => { const { pluginCommand } = await import("/src/plugins/client.ts"); await pluginCommand("import", { code }); }, revised);
  await page.getByRole("navigation", {name:"分类目录"}).getByRole("button", {name:"修订后的分类",exact:true}).waitFor();
  assert((await call(ids[0])).filter(c => c.method === "catalog.getCategories").length > metadataCalls, "Same-version replacement invalidates category metadata");

  const proxyState = await dispatch({ action: "proxy.get", params: {} });
  assert(proxyState.ok, JSON.stringify(proxyState));
  await page.locator(".category-plugin-search").getByRole("button", { name: "代理设置", exact: true }).click();
  const proxyDialog = page.getByRole("dialog", { name: "代理设置", exact: true });
  await proxyDialog.waitFor();
  const pluginProxySelect = proxyDialog.getByRole("combobox", { name: "当前片源代理", exact: true });
  assert.equal(await pluginProxySelect.inputValue(), "default");
  await Promise.all([
    page.waitForResponse(response => response.url().endsWith("/__hpp_test_ipc")
      && response.request().postDataJSON()?.action === "proxy.plugin.set" && response.status() === 200),
    pluginProxySelect.selectOption("direct"),
  ]);
  assert.equal((await dispatch({ action: "list", params: {} })).value.find(p => p.meta.id === ids[0]).proxyMode, "direct");
  await Promise.all([
    page.waitForResponse(response => response.url().endsWith("/__hpp_test_ipc")
      && response.request().postDataJSON()?.action === "proxy.plugin.set" && response.status() === 200),
    pluginProxySelect.selectOption("default"),
  ]);
  assert.equal((await dispatch({ action: "list", params: {} })).value.find(p => p.meta.id === ids[0]).proxyMode, "default");

  if (proxyState.value.builtinAvailable) {
    const probeOrigin = http.createServer((_req, res) => { res.writeHead(204); res.end(); });
    await new Promise(resolve => probeOrigin.listen(0, "127.0.0.1", resolve));
    const originPort = probeOrigin.address().port;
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
      const closeBoth = () => { upstream.destroy(); clientSocket.destroy(); };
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
        `  - { name: Proxy, type: fallback, url: http://127.0.0.1:${originPort}/, proxies: [Good, Broken] }`,
        "rules: [ 'MATCH,Proxy' ]",
      ].join("\n");
      const prepared = await dispatch({ action: "proxy.prepare", params: { input: { kind: "yaml", name: "CategoryProxyTest", yaml } } });
      assert(prepared.ok, JSON.stringify(prepared));
      const saved = await dispatch({ action: "proxy.set", params: { source: "builtin", policy: "proxy", draftId: prepared.value.draftId } });
      assert(saved.ok, JSON.stringify(saved));
      await page.evaluate(() => window.dispatchEvent(new Event("hpp.proxy.changed")));
      await proxyDialog.getByLabel("Proxy 节点", { exact: true }).waitFor();
      await proxyDialog.getByRole("button", { name: "测试节点", exact: true }).click();
      const goodItem = proxyDialog.locator(".hg-proxy-node-item").filter({ hasText: "Good" });
      const brokenItem = proxyDialog.locator(".hg-proxy-node-item").filter({ hasText: "Broken" });
      await goodItem.filter({ hasText: /\d+\s*ms/ }).waitFor({ timeout: 10000 });
      await brokenItem.and(proxyDialog.locator('[data-state="fail"]')).waitFor({ timeout: 10000 });
      await Promise.all([
        page.waitForResponse(response => response.url().endsWith("/__hpp_test_ipc")
          && response.request().postDataJSON()?.action === "proxy.set" && response.status() === 200),
        goodItem.click(),
      ]);
      assert.equal(await proxyDialog.getByLabel("Proxy 节点", { exact: true }).inputValue(), "Good");
    } finally {
      await new Promise(resolve => connectProxy.close(resolve));
      await new Promise(resolve => probeOrigin.close(resolve));
      await dispatch({ action: "proxy.set", params: { source: "system", policy: "auto", removeProfile: true } });
    }
  }
  await proxyDialog.getByRole("button", { name: "关闭代理设置", exact: true }).click();
  await proxyDialog.waitFor({ state: "detached" });

  const manyId = "fixture.many-categories", manyName = "多分类滚动测试源";
  const manyCode = `export const meta = { id: ${JSON.stringify(manyId)}, name: ${JSON.stringify(manyName)}, version: "1.0.0", protocol: 1 };
    const categories = Array.from({ length: 40 }, (_, i) => ({ id: "cat-" + String(i + 1).padStart(2, "0"), label: "分类 " + String(i + 1).padStart(2, "0") }));
    export default () => ({
      catalog: {
        getCategories() { return categories; },
        list({ categoryId }) {
          const label = categories.find(c => c.id === categoryId)?.label || categoryId;
          return { items: Array.from({ length: 24 }, (_, n) => ({ id: categoryId + "-" + n, title: label + " · 影片 " + n })), next: null };
        },
      },
      media: {
        getDetail({ id }) { return { id, title: id, playlists: [{ id: "main", episodes: [{ id: "ep", index: 1 }] }] }; },
        resolvePlayback() { return { streams: [{ url: "https://media.example/fixture.mp4", format: "progressive" }] }; },
      },
    });`;
  assert((await dispatch({ action: "import", params: { code: manyCode } })).ok);
  try {
    await page.evaluate(() => window.dispatchEvent(new Event("hpp.changed")));
    await selectCategorySource(page, manyName);
    await page.getByRole("button", { name: "分类 01 · 影片 0", exact: true }).waitFor();
    assert.equal(await page.getByRole("searchbox", { name: "搜索当前插件", exact: true }).count(), 0);
    assert.equal(await page.locator(".category-plugin-search").getByRole("button", { name: "代理设置", exact: true }).count(), 1);

    const categoryNav = page.getByRole("navigation", { name: "分类目录" });
    const resultsScroll = page.locator(".category-results-scroll");
    const desktopMetrics = await page.evaluate(() => {
      const nav = document.querySelector('.refined-category-directory nav');
      const results = document.querySelector('.category-results-scroll');
      const body = document.querySelector('.category-page-body');
      const layout = document.querySelector('.refined-category-layout');
      const headerBox = document.querySelector('.hg-titlebar')?.getBoundingClientRect();
      const pickerBox = document.querySelector('.category-source-picker')?.getBoundingClientRect();
      const dirBox = document.querySelector('.refined-category-directory')?.getBoundingClientRect();
      const resBox = document.querySelector('.refined-category-results')?.getBoundingClientRect();
      return {
        navScrollable: !!nav && nav.scrollHeight > nav.clientHeight,
        resultsScrollable: !!results && results.scrollHeight > results.clientHeight,
        bodyOverflowY: body ? getComputedStyle(body).overflowY : null,
        layoutOverflowY: layout ? getComputedStyle(layout).overflowY : null,
        docScrollTop: document.documentElement.scrollTop,
        threeRegions: !!headerBox && !!pickerBox && !!dirBox && !!resBox
          && headerBox.bottom <= pickerBox.top + 1
          && pickerBox.bottom <= dirBox.top + 1
          && Math.max(pickerBox.right, dirBox.right) <= resBox.left + 1,
      };
    });
    assert.deepEqual(desktopMetrics, {
      navScrollable: true,
      resultsScrollable: true,
      bodyOverflowY: "hidden",
      layoutOverflowY: "hidden",
      docScrollTop: 0,
      threeRegions: true,
    });

    await resultsScroll.evaluate(el => { el.scrollTop = 400; });
    assert((await resultsScroll.evaluate(el => el.scrollTop)) > 0);
    assert.equal(await categoryNav.evaluate(el => el.scrollTop), 0, "Scrolling videos does not scroll categories");

    const cat35 = categoryNav.getByRole("button", { name: "分类 35", exact: true });
    await cat35.scrollIntoViewIfNeeded();
    const navScrollBeforeClick = await categoryNav.evaluate(el => el.scrollTop);
    assert(navScrollBeforeClick > 0, "Category list scrolls independently to lower categories");
    await cat35.click();
    const cat35First = page.getByRole("button", { name: "分类 35 · 影片 0", exact: true });
    await cat35First.waitFor();
    assert((await categoryNav.evaluate(el => el.scrollTop)) > 0, "Switching category keeps category list scroll");
    assert.equal(await resultsScroll.evaluate(el => el.scrollTop), 0, "Switching category resets video scroll to top");

    const viewport = page.viewportSize();
    const resultsBox = await resultsScroll.boundingBox();
    const card35Box = await cat35First.boundingBox();
    assert(card35Box.y >= resultsBox.y - 1 && card35Box.y + card35Box.height <= resultsBox.y + resultsBox.height + 1);
    assert(card35Box.y >= 0 && card35Box.y + card35Box.height <= viewport.height);

    try {
      await page.setViewportSize({ width: 390, height: 844 });
      const mobileMetrics = await page.evaluate(() => {
        const nav = document.querySelector('.refined-category-directory nav');
        const results = document.querySelector('.category-results-scroll');
        const navBox = nav.getBoundingClientRect();
        const resBox = results.getBoundingClientRect();
        return {
          flexDirection: getComputedStyle(nav).flexDirection,
          overflowsHorizontally: nav.scrollWidth > nav.clientWidth,
          height: navBox.height,
          aboveResults: navBox.bottom <= resBox.top + 1,
          resultsScrollable: results.scrollHeight > results.clientHeight,
        };
      });
      assert.equal(mobileMetrics.flexDirection, "row");
      assert(mobileMetrics.overflowsHorizontally);
      assert(mobileMetrics.height < 80);
      assert(mobileMetrics.aboveResults);
      assert(mobileMetrics.resultsScrollable);

      await resultsScroll.evaluate(el => { el.scrollTop = 300; });
      assert((await resultsScroll.evaluate(el => el.scrollTop)) > 0);
      const cat36 = categoryNav.getByRole("button", { name: "分类 36", exact: true });
      await cat36.scrollIntoViewIfNeeded();
      await cat36.click();
      const cat36First = page.getByRole("button", { name: "分类 36 · 影片 0", exact: true });
      await cat36First.waitFor();
      assert.equal(await resultsScroll.evaluate(el => el.scrollTop), 0);
      const mobileResultsBox = await resultsScroll.boundingBox();
      const card36Box = await cat36First.boundingBox();
      assert(card36Box.y >= mobileResultsBox.y - 1 && card36Box.y + card36Box.height <= Math.min(mobileResultsBox.y + mobileResultsBox.height, 844) + 1);
    } finally {
      await page.setViewportSize(viewport);
    }
  } finally {
    assert((await dispatch({ action: "remove", params: { id: manyId } })).ok);
  }

  await rail.getByRole("button", { name: "首页", exact: true }).click();
  for (const id of ids) assert((await dispatch({ action: "remove", params: { id } })).ok);
  await page.reload();
  report.passed.push("Category and search source strips with icon paging and centered selection, loading only the selected category, independent category/video scrolling across desktop and narrow viewports, recommendation refresh preserving existing content, viewport pagination with failed-cursor retry, ID deduplication, repeated-cursor termination, filter/query cancellation and independent multi-source search all use production UI");
}
