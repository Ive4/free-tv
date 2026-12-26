import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

export async function testPluginAggregateSearch({ browser, connectPage, dispatch, root, ui, base, report }) {
  const template = await readFile(join(root, "src-tauri/crates/hpp/tests/fixtures/aggregate-search.js"), "utf8");
  const indices = Array.from({ length: 60 }, (_, i) => String(i).padStart(2, "0"));
  const fixtureIds = indices.map(index => `fixture.aggregate-${index}`);
  const install = async (index, id = `fixture.aggregate-${index}`) => {
    const code = template.replaceAll("__SOURCE_INDEX__", index).replaceAll("__SOURCE_ID__", id).replaceAll("__BASE_URL__", base);
    const imported = await dispatch({ action: "import", params: { code } });
    assert(imported.ok && imported.value.status === "ready", JSON.stringify(imported));
  };
  await install("01", "all");

  const page = await browser.newPage({
    userAgent: "Mozilla/5.0 (Linux; Android 14; Pixel 7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36",
    viewport: { width: 390, height: 844 },
    isMobile: true,
    hasTouch: true,
  });
  await connectPage(page);
  const calls = [], cancelled = new Set(), pending = new Set(), gates = new Map();
  let peakSearchCalls = 0;
  const hold = (query, pluginId) => {
    const { promise, resolve } = Promise.withResolvers();
    gates.set(query, { promise, pluginId });
    return () => { gates.delete(query); resolve(); };
  };
  await page.route("**/__hpp_test_ipc", async route => {
    const request = route.request().postDataJSON();
    if (request.action === "cancel") {
      const response = await dispatch(request);
      assert(response.ok, JSON.stringify(response));
      cancelled.add(request.params.requestId);
      return route.fulfill({ json: response });
    }
    if (request.action !== "call" || request.params.method !== "search.search") return route.fallback();
    const { id, requestId, args: { query, cursor } } = request.params;
    const call = { id, requestId, query, cursor, response: null };
    calls.push(call);
    pending.add(requestId);
    peakSearchCalls = Math.max(peakSearchCalls, pending.size);
    const gate = gates.get(query);
    call.response = await dispatch(request);
    if (gate && (!gate.pluginId || gate.pluginId === id)) await gate.promise;
    pending.delete(requestId);
    await route.fulfill({ json: call.response });
  });
  await page.addInitScript(order => {
    localStorage.setItem("hpp.startPage", JSON.stringify("search"));
    localStorage.setItem("hpp.preferences", JSON.stringify({ order, searchMode: "all" }));
  }, fixtureIds);
  await page.goto(`${ui}tests/plugins.html`);

  const field = page.getByRole("textbox", { name: "搜索所有插件" });
  const form = page.locator(".hpp-search");
  const rail = page.getByRole("navigation", { name: "主导航" });
  const scope = page.locator(".refined-scope-segments");
  const progress = (done, total = 60) => page.getByText(`已搜索 ${done}/${total} 个来源`, { exact: true });
  const result = title => page.locator(".legacy-search-poster").getByText(title, { exact: true });
  const queryCalls = query => calls.filter(call => call.query === query);
  const submit = async query => {
    await field.fill(query);
    await form.getByRole("button", { name: "搜索", exact: true }).click();
  };
  const waitUntil = async (predicate, message) => {
    const deadline = Date.now() + 15_000;
    while (!predicate() && Date.now() < deadline) await delay(20);
    assert(predicate(), message);
  };
  const openScope = async () => {
    const toggle = page.getByRole("button", { name: /搜索范围.*个来源/ });
    if (await toggle.getAttribute("aria-expanded") === "false") await toggle.click();
  };
  const scrollToMore = async () => {
    await page.locator(".hpp-more:visible").last().scrollIntoViewIfNeeded();
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  };

  const more = page.getByRole("button", { name: "加载更多 · 聚合片源 01", exact: true });
  await submit("单源综合分页");
  await progress(1, 1).waitFor();
  await scrollToMore();
  assert.deepEqual(queryCalls("单源综合分页").map(call => call.cursor), [undefined], "All mode remains manual with only one eligible source");
  await more.click();
  await result("单源综合分页 · 下一页").waitFor();
  await more.waitFor({ state: "detached" });
  assert.equal(await page.getByRole("alert").count(), 0);

  await submit("空字符串游标");
  await progress(1, 1).waitFor();
  await more.waitFor();
  assert.deepEqual(queryCalls("空字符串游标").map(call => call.cursor), [undefined]);
  await more.click();
  await result("空字符串游标 · 下一页").waitFor();
  await more.waitFor({ state: "detached" });
  assert.equal(await page.getByRole("alert").count(), 0);
  assert.deepEqual(queryCalls("空字符串游标").map(call => call.cursor), [undefined, ""]);
  assert.equal(await more.count(), 0);

  await openScope();
  await scope.getByRole("button", { name: "单选", exact: true }).click();
  await page.getByRole("radio", { name: "聚合片源 01", exact: true }).check();
  await submit("all 片源分页");
  await progress(1, 1).waitFor();
  await scrollToMore();
  await waitUntil(() => queryCalls("all 片源分页").some(call => call.id === "all" && call.cursor === "opaque:next"),
    "A plugin with ID all still paginates automatically in single-source mode");
  await result("all 片源分页 · 下一页").waitFor();
  await more.waitFor({ state: "detached" });
  assert.equal(await page.getByRole("alert").count(), 0);
  report.passed.push("A literal all plugin ID maintains single-source automatic pagination");

  await rail.getByRole("button", { name: "分类", exact: true }).click();
  const categoryCard = title => page.locator(".hpp-media-card").getByText(title, { exact: true });
  await categoryCard("空游标分类 · 0").waitFor();
  await scrollToMore();
  await categoryCard("空游标分类 · 下一页").waitFor();
  await page.getByRole("alert").filter({ hasText: "重复分页游标" }).waitFor();
  report.passed.push("All mode with only one source still needs a click, and search plus category pagination pass an empty cursor unchanged and stop on repeats");

  assert((await dispatch({ action: "remove", params: { id: "all" } })).ok);
  for (const index of indices) await install(index);
  await page.reload();
  await page.getByText("全部 60 个来源", { exact: true }).waitFor();
  peakSearchCalls = 0;

  const releaseMixed = hold("混合查询", fixtureIds[0]);
  try {
    await submit("混合查询");
    await result("混合查询 · 01").waitFor();
    assert.equal(peakSearchCalls, 3, "Aggregate searches dispatch no more than three live plugin calls");
    assert(queryCalls("混合查询").some(call => call.id === fixtureIds[0] && pending.has(call.requestId)));
    await form.evaluate(node => node.requestSubmit());
    await result("混合查询 · 01").click();
    const detail = page.getByRole("dialog", { name: "作品详情" });
    await detail.getByText("混合查询 · 01", { exact: true }).first().waitFor();
    await detail.getByRole("button", { name: "关闭详情", exact: true }).click();
    await result("混合查询 · 01").waitFor();
    await progress(59).waitFor();
    assert.equal(await result("混合查询 · 00").count(), 0);
    assert(!queryCalls("混合查询").some(call => cancelled.has(call.requestId)));
  } finally {
    releaseMixed();
  }
  await progress(60).waitFor();
  await result("混合查询 · 59").waitFor();
  await result("混合查询 · 00").waitFor();
  const firstPageIds = queryCalls("混合查询").filter(call => call.cursor === undefined).map(call => call.id);
  assert.deepEqual([...firstPageIds].sort(), fixtureIds);
  assert.equal(await progress(60).count(), 1);
  await page.getByRole("button", { name: "重试 聚合片源 03", exact: true }).waitFor();
  await scrollToMore();
  const nextPageCallsBeforeClick = queryCalls("混合查询").filter(call => call.cursor !== undefined).length;
  assert.equal(nextPageCallsBeforeClick, 0);
  await more.click();
  await result("混合查询 · 01 · 下一页").waitFor();
  const nextPageCursorAfterClick = queryCalls("混合查询").find(call => call.cursor !== undefined)?.cursor;
  assert.equal(nextPageCursorAfterClick, "opaque:next");
  assert.equal(await result("混合查询 · 01").count(), 1);
  await more.waitFor({ state: "detached" });
  assert.equal(await page.getByRole("alert").count(), 0);
  assert.equal(await progress(60).count(), 1);
  report.passed.push("Three in-flight aggregate searches, all sixty first pages, fast result detail and return with a slow source pending, duplicate submit coalescing, manual opaque-cursor pagination and deduplication");

  const releaseGrouping = hold("同名结果", fixtureIds[0]);
  const mergedCard = page.locator(".legacy-search-poster").filter({ has: page.getByText("同名作品", { exact: true }) });
  const focusedCard = page.locator(".legacy-search-poster").filter({ has: page.getByText("保留焦点", { exact: true }) });
  const position = card => card.evaluate(node => {
    const { x, y } = node.getBoundingClientRect();
    return { x, y, index: Array.from(node.parentElement.children).indexOf(node) };
  });
  let mergedNode, focusedNode, beforeMerged, beforeFocused;
  try {
    await submit("同名结果");
    await progress(59).waitFor();
    await focusedCard.focus();
    mergedNode = await mergedCard.elementHandle();
    focusedNode = await focusedCard.elementHandle();
    beforeMerged = await position(mergedCard);
    beforeFocused = await position(focusedCard);
    assert.equal(await mergedCard.locator('img[src*="/hpp/"]').count(), 0);
  } finally {
    releaseGrouping();
  }
  await progress(60).waitFor();
  await mergedCard.getByText(/2 个来源/).first().waitFor();
  assert.equal(await mergedCard.count(), 1);
  assert(await mergedCard.evaluate((node, before) => node === before, mergedNode), "A late cover keeps the original merged card mounted");
  assert(await focusedCard.evaluate((node, before) => node === before && node === document.activeElement, focusedNode), "The adjacent card retains DOM identity and focus");
  assert.deepEqual(await position(mergedCard), beforeMerged);
  assert.deepEqual(await position(focusedCard), beforeFocused);
  await page.waitForFunction(() => Array.from(document.querySelectorAll(".legacy-search-poster img")).some(img => img.naturalWidth > 0));
  await mergedCard.click();
  const choices = page.locator(".hpp-source-choice");
  await choices.getByRole("button", { name: /聚合片源 01/ }).waitFor();
  await choices.getByRole("button", { name: /聚合片源 00/ }).waitFor();
  await choices.getByRole("button", { name: /聚合片源 01/ }).click();
  const groupedDetail = page.getByRole("dialog", { name: "作品详情" });
  await groupedDetail.getByText("快源作品", { exact: true }).first().waitFor();
  await groupedDetail.getByRole("button", { name: "关闭详情", exact: true }).click();
  report.passed.push("A late matching result adds its own cover and source while preserving card positions, DOM nodes, keyboard focus and detail identity");

  await submit("分栏分页");
  await progress(60).waitFor();
  const strip = page.getByRole("navigation", { name: "搜索结果来源" });
  await strip.getByTitle("聚合片源 01", { exact: true }).click();
  await result("分栏分页 · 01 · 下一页").waitFor();
  assert.equal(queryCalls("分栏分页").find(call => call.cursor !== undefined)?.cursor, "opaque:next");
  await strip.getByTitle("全部", { exact: true }).click();
  report.passed.push("A specific source tab still loads its next page automatically");

  const cancelQuery = async (query, change) => {
    const release = hold(query);
    let stale;
    try {
      await submit(query);
      await waitUntil(() => queryCalls(query).filter(call => call.response?.ok).length >= 3, `Three held successes for ${query}`);
      stale = queryCalls(query);
      assert.equal(stale.length, 3);
      await change();
      await waitUntil(() => stale.every(call => cancelled.has(call.requestId)), `Cancellation IDs received for ${query}`);
      assert.equal(queryCalls(query).length, 3);
      assert(stale.every(call => pending.has(call.requestId)));
    } finally {
      release();
    }
    await waitUntil(() => stale.every(call => !pending.has(call.requestId)), `Held responses released for ${query}`);
  };

  await cancelQuery("旧关键词", async () => {
    await submit("新关键词");
    await progress(0).waitFor();
    assert.equal(queryCalls("新关键词").length, 0, "A new query waits for the old responses to settle before dispatching");
  });
  await progress(60).waitFor();
  await result("新关键词 · 59").waitFor();
  assert.equal(queryCalls("旧关键词").length, 3);
  assert.equal(await page.locator(".legacy-search-poster").filter({ hasText: "旧关键词" }).count(), 0);

  await openScope();
  await cancelQuery("范围变更", async () => {
    await scope.getByRole("button", { name: "单选", exact: true }).click();
    await page.getByRole("radio", { name: "聚合片源 00", exact: true }).waitFor();
  });
  await submit("单源新结果");
  await progress(1, 1).waitFor();
  await result("单源新结果 · 00").waitFor();
  assert.equal(queryCalls("范围变更").length, 3);
  assert.equal(await page.locator(".legacy-search-poster").filter({ hasText: "范围变更" }).count(), 0);
  await scope.getByRole("button", { name: "全部", exact: true }).click();

  await cancelQuery("即将清空", async () => {
    await page.getByRole("button", { name: "清除搜索", exact: true }).click();
    await page.getByRole("heading", { name: "搜索历史", exact: true }).waitFor();
  });
  await cancelQuery("即将离开", async () => {
    await rail.getByRole("button", { name: "分类", exact: true }).click();
    await page.locator(".hpp-category-page").waitFor();
    assert.equal(await rail.getByRole("button", { name: "分类", exact: true }).getAttribute("aria-current"), "page");
  });
  await rail.getByRole("button", { name: "搜索", exact: true }).click();
  await page.getByRole("heading", { name: "搜索历史", exact: true }).waitFor();
  for (const query of ["即将清空", "即将离开"]) assert.equal(queryCalls(query).length, 3);
  assert.equal(await page.locator(".legacy-search-poster").count(), 0);
  assert.equal(peakSearchCalls, 3);
  report.passed.push("Replacing query, changing scope, clearing, and leaving cancel exact request IDs, discard queued work and ignore late successful responses");

  const releaseEmpty = hold("全空查询", fixtureIds[0]);
  const empty = page.getByText("没有找到相关内容", { exact: true });
  try {
    await submit("全空查询");
    await progress(59).waitFor();
    assert.equal(await empty.count(), 0);
  } finally {
    releaseEmpty();
  }
  await empty.waitFor();
  await progress(60).waitFor();
  await submit("全失败查询");
  await page.getByText("搜索失败", { exact: true }).waitFor();
  await progress(60).waitFor();
  assert.equal(await empty.count(), 0);
  await page.getByRole("button", { name: "重试 聚合片源 03", exact: true }).click();
  await result("全失败查询 · 03").waitFor();
  assert.equal(await progress(60).count(), 1);
  assert.equal(await page.getByText("搜索失败", { exact: true }).count(), 0);
  report.passed.push("All-empty state waits for every source, all failures have a distinct state, and retrying one source retains the completed first-pass count");
  await page.close();
}
