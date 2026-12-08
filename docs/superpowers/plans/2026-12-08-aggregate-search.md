# 聚合搜索分批执行实施计划

> **执行要求**　按任务使用 `superpowers:subagent-driven-development` 或 `superpowers:executing-plans`。用复选框记录实施进度。

**目标**　搜索自动覆盖所选片源，首批结果可立即打开，手机在整轮搜索期间仍能输入、滚动和返回。

**架构**　搜索页用一个队列调度首页、重试和翻页，并按查询隔离取消和结果。新增条目进入按标题索引的分组。结果视图按可视范围挂载卡片与封面，热搜按浏览位置读取。

**技术栈**　React 19、TypeScript 5.9、Tauri 2、Rust QuickJS `dev_host`、Playwright Chromium 和 `node:test`。

**设计**　[聚合搜索分批执行](../specs/2026-12-08-aggregate-search-design.md)

## 全局约束

- 综合搜索自动尝试所选范围内每个片源的首页。并发上限从 3 开始。沿用 `limit: 40`、插件提供的不透明游标、现有片源资格筛选及单选和多选设置。
- 综合结果用已有的「加载更多」按钮取后续页。进入具体片源分栏后保留该来源的滚动分页。改词、切换范围或筛选、清除和离开时结束旧查询。
- 结果按归一化标题、年份及类型合并。保留分源结果、片源选择、图片归属、网格和详细卡片、键盘与遥控器焦点。
- 使用仓库的 Node.js 22、pnpm 10 和既有宿主依赖。实现前按 `AGENTS.md` 第 7 节阅读协议总览、相关章节、实现范围与公开支持状态。图片继续使用 `assets.prepare` 和 `media.release`。
- 集成使用 60 个测试片源和每源 40 条结果。公开文档与实现一起交付。真机验收记录设备、应用版本和实际数据。 [开发环境](../../DEVELOPMENT.md) · [插件协议](../../plugin-protocol/README.md)

## 审查重点

1. 换词或离开时旧查询还有排队任务及迟到回包。队列停止派发旧任务，回包只影响所属查询（任务 1）。
2. 首个片源为空、末个片源有结果，或首轮全部失败。进度保持准确，末个结果可访问，失败可重试（任务 1）。
3. 同名条目先缺年份或类型，随后出现互相冲突的版本。已显示的作品保持标识，冲突版本各自成组（任务 2）。
4. 电视焦点跨越挂载范围，或旧封面批次在卸载后才返回。下一个作品可聚焦，离开后的会话会释放，返回详情前的位置可恢复（任务 3）。
5. 热搜分栏尚未露出，用户已提交或切换搜索范围。向可见范围附近的片源取词，丢弃旧范围的迟到热词（任务 4）。

## 文件分工

| 文件 | 责任 |
| --- | --- |
| `src/plugins/useSearchResults.ts`（新增）、`src/plugins/BrowsePages.tsx` | 查询队列、分页和进度。搜索页连接范围、筛选、路由与展示。 |
| `src/plugins/searchModel.ts`、`tests/search-model.test.mjs`（新增） | 标题分组、稳定作品标识和模型回归。 |
| `src/plugins/SearchPosters.tsx`、`src/plugins/discovery.css` | 按可视区挂载搜索卡片，按片源登记封面，保留布局和焦点。 |
| `src/plugins/SearchTrending.tsx`（新增） | 空闲搜索页的热搜分栏与请求生命周期。 |
| `scripts/test-plugins.mjs`、`scripts/test-plugin-aggregate-search.mjs`（新增）、`src-tauri/crates/hpp/tests/fixtures/aggregate-search.js`（新增） | 复用真实宿主及浏览器测试入口。合成片源可用于手机验收。 |
| `scripts/test-plugin-browsing.mjs`、`docs/plugin-protocol/06-capabilities.md`、`docs/plugin-protocol/08-frontend.md` | 原有分页和分栏回归，记录实际搜索策略。核对 `IMPLEMENTATION.md` 与 `docs/developers/status.md` 后更新实际变化项。 |

---

### 任务 1　限制搜索并发并覆盖所有片源

**文件**　新增 `src/plugins/useSearchResults.ts`、`scripts/test-plugin-aggregate-search.mjs` 和 `src-tauri/crates/hpp/tests/fixtures/aggregate-search.js`。修改 `src/plugins/BrowsePages.tsx`、`scripts/test-plugins.mjs`。

**接口**　`useSearchResults(plugins: readonly InstalledPlugin[], scopeKey: string): { run: SearchRun | null; submit(query: string, filters: Record<string, string[]>): void; more(pluginId: string): void; retry(pluginId: string): void; clear(): void }`。`SearchRun` 包含 `id: number`、`query: string`、`completed: number` 和 `sources: ReadonlyMap<string, SearchSourceResult>`。`SearchSourceResult` 以 `kind` 区分 `queued`、`loading`、`failed`（`message`）及 `ready`（`page: Page<MediaItem>` 和 `pagination`）。`pagination.kind` 为 `idle`、`queued`、`loading`、`failed` 或 `stopped`，失败和停止附 `message`。

- [ ] **写真实宿主回归 `testPluginAggregateSearch({ browser, connectPage, dispatch, root, ui, base, report })`。** 在 `scripts/test-plugins.mjs` 接入 `--aggregate-search`。夹具模板用 `__SOURCE_INDEX__` 和 `__BASE_URL__` 接收编号与本地测试服务地址。导入 `fixture.aggregate-00` 至 `fixture.aggregate-59`，设置 `hpp.startPage` 为 `search`、`hpp.preferences.order` 为夹具顺序。用 Android UA 和 390 × 844 视口。记录 `__hpp_test_ipc` 的 `call`、`cancel` 与响应，经 `dispatch` 请求真实宿主。混合查询让第 00 源延迟，第 01 源快速命中，第 02 源返回空结果，第 03 源首次失败，第 59 源返回独有作品。先在第 00 源的回包还保留时打开第 01 源作品并返回，再放行第 00 源。分页场景用返回 `opaque:next` 的第 01 源，滚到按钮后核对下一页请求数为 0，点击后核对游标。

  ```js
  assert.equal(peakSearchCalls, 3);
  assert.deepEqual([...firstPageIds].sort(), fixtureIds);
  assert.equal(await page.getByText("已搜索 60/60 个来源", { exact: true }).count(), 1);
  assert.equal(nextPageCallsBeforeClick, 0);
  assert.equal(nextPageCursorAfterClick, "opaque:next");
  ```

  在回包前提交同一词，核对每源首页只派发一次。再替换关键词，并分别覆盖改范围、清空和离开，核对旧请求 ID 收到取消、旧队列无法继续派发、放行迟到结果后只看见新查询。全空时等首轮结束才提示「没有找到相关内容」，全部失败时提示「搜索失败」，单源重试仍可返回结果。

- [ ] **跑失败用例。** `pnpm test:plugins --aggregate-search` 应在并发断言失败，当前实现同时派发超过 3 个首页调用。
- [ ] **实现队列和搜索页接线。** 同一视图中的查询共享 3 个在途名额。调用结束才释放名额，随后派发下一项。每一轮持有关键词、筛选快照和片源修订。`scopeKey` 由搜索模式及有序的 `[pluginId, revision]` 列表编码。取消时清除待派发任务并调用 `usePluginRequests().cancelAll()`，按 `run.id` 丢弃过期响应。来源首页完成只计入一次，翻页沿用去重和重复游标保护。`PluginSearch` 从 `run.sources.size` 读取总数，在现有结果摘要显示「已搜索 N/M 个来源」。所有来源完成才给出综合空态。综合栏的 `PageLoadMore` 传 `auto={false}`，具体片源栏保留自动分页。保留 `initialQuery` 入口、单源筛选和联想。
- [ ] **跑通过用例。** `pnpm test:plugins --aggregate-search` 与 `pnpm test:plugins --browsing` 均退出 0，报告包含搜索调度及原有分页断言。
- [ ] **提交。** `git commit -m "perf(search): bound aggregate plugin calls"`。只暂存本任务文件。

### 任务 2　增量合并同名作品

**文件**　修改 `src/plugins/searchModel.ts`、`src/plugins/useSearchResults.ts`、`src/plugins/BrowsePages.tsx`、`src/plugins/SearchPosters.tsx` 和聚合回归脚本。新增 `tests/search-model.test.mjs`。

**接口**　保留 `SearchHit` 和 `normalizedTitle(title: string): string`。新增 `SearchGroup { key: string; hits: readonly SearchHit[] }`、`searchHitKey(hit: SearchHit): string`、`SearchIndex.append(hits: readonly SearchHit[]): readonly SearchGroup[]`。`SearchRun` 的 `groups: readonly SearchGroup[]` 提供综合列表，具体片源列表以 `searchHitKey` 为每张卡片的标识。

- [ ] **写模型回归 `appends compatible hits without changing the published group`。** 先用无年份和类型的 `Ａ！` 建组，再追加 `A` 的 2026 年电影、2025 年电影、2026 年短剧以及重复的 2026 年电影。追加 60 × 40 个不同标题检查各自可访问。浏览器夹具让慢源的同名结果在另一张已聚焦卡片展示后抵达，核对原焦点、位置和更新后的来源数。

  ```js
  assert.deepEqual(after.map(group => group.hits.map(hit => hit.pluginId)), [["a", "b"], ["c"], ["d"]]);
  assert.equal(after[0].key, before[0].key);
  assert.equal(before[0].hits.length, 1);
  assert.equal(distinctGroups.length, 2400);
  ```

- [ ] **跑失败用例。** `node --experimental-strip-types --test tests/search-model.test.mjs` 应因缺少 `SearchIndex` 导出失败。
- [ ] **实现增量分组。** 每轮查询单独持有 `SearchIndex`，按来源页面抵达顺序追加本次去重后的新条目。用规范化标题定位候选，只在该标题下匹配已知的年份和类型。多个兼容候选选首次展示的分组，`key` 用首条命中的 `[pluginId, item.id]` 编码。保留每组现有顺序，向 React 发布的快照及分组对象保持不可变。把卡片按结果顺序放在同一父节点下并以分组 `key` 固定 DOM 身份。封面批次独立按来源组织，后到的更合适封面可更新原卡片。删除迁移后的 `mergeSearch` 调用及实现。
- [ ] **跑通过用例。** `node --experimental-strip-types --test tests/search-model.test.mjs`、`pnpm test:plugins --aggregate-search` 和 `pnpm exec tsc --noEmit` 退出 0。
- [ ] **提交。** `git commit -m "perf(search): index results by normalized title"`。只暂存本任务文件。

### 任务 3　限制卡片和图片会话的规模

**文件**　修改 `src/plugins/SearchPosters.tsx`、`src/plugins/BrowsePages.tsx`、`src/plugins/discovery.css`、`scripts/test-plugin-aggregate-search.mjs` 和 `scripts/test-plugin-browsing.mjs`。沿用 `src/plugins/MediaCards.tsx` 的 `useAssetUrls`。

**接口**　`SearchPosters({ groups, plugins, viewMode, scrollRef, resultKey, open }: { groups: readonly SearchGroup[]; plugins: Readonly<Record<string, InstalledPlugin>>; viewMode: "grid" | "detail"; scrollRef: RefObject<HTMLDivElement | null>; resultKey: string; open(group: SearchGroup): void }): React.JSX.Element`。`scrollRef` 指向 `.refined-search-scroll`，`resultKey` 由查询 ID 和当前分栏组成，追加页面时保持稳定。

- [ ] **写视口和焦点回归。** 压力词使 60 源各返回 40 个不同标题及封面，其中末源最后到达，标题「片源 59 · 39」可在底部打开。记录画面稳定后挂载的卡片数和 `assets.prepare` 返回而尚未释放的封面数。在网格、详细卡片和调整视口后滚动至首尾，确认图文归属。延迟一次带 `headers` 的封面回包，先滚过区域，再交付回包并等待对应 `media.release`。用现有 `HGhubTV` UA 的 1280 × 720 页面按方向键跨两段，再打开详情并返回，断言同一作品仍有焦点且位于原处。

  ```js
  assert.equal(loadedResultCount, 2400);
  assert((await page.locator(".legacy-search-poster").count()) <= 80);
  assert(livePreparedCovers <= 80);
  assert(releasedSessionIds.has(delayedCoverSessionId));
  assert.equal(restoredFocusedTitle, openedTitle);
  ```

  将 `--browsing` 对所有 23 张卡片同时存在的断言改为核对逻辑结果数及滚动后可达的最后一张。保留对重复游标和去重的断言。

- [ ] **跑失败用例。** `pnpm test:plugins --aggregate-search` 应在卡片或封面规模断言失败。
- [ ] **实现按视口挂载。** `SearchPosters` 从原有网格列数切分完整结果行，每 4 行作为一段。用滚动容器的视口和前后各一屏选择挂载的段。用占位高度保留全长滚动，`ResizeObserver` 更新实际段高，宽度或视图模式变化时重算列数和高度。用作品 `key` 恢复首个可见或已聚焦结果的位置。保留焦点所在段及其相邻段，让现有电视方向键能继续找到下一行。打开详情或来源选择时保留作品锚点。
- [ ] **让封面随已挂载段登记。** 用各作品实际选定的封面来源对当前段分批调用 `useAssetUrls`。卡片 DOM 仍以分组 `key` 为身份。回包按来源和图片映射给对应卡片。段卸载、换词或更换封面时沿用图片会话释放逻辑，过期回包不得覆盖新封面。
- [ ] **跑通过用例。** `pnpm test:plugins --aggregate-search`、`pnpm test:plugins --browsing` 和 `pnpm test:plugins --android-tv` 均退出 0。压力用例在两个视图中通过卡片、封面、焦点及返回断言。
- [ ] **提交。** `git commit -m "perf(search): window result cards and prepare visible covers"`。只暂存本任务文件。

### 任务 4　按需读取热搜并验收整轮搜索

**文件**　新增 `src/plugins/SearchTrending.tsx`。修改 `src/plugins/BrowsePages.tsx`、`scripts/test-plugin-aggregate-search.mjs`、`docs/plugin-protocol/06-capabilities.md`、`docs/plugin-protocol/08-frontend.md`。核对实现进度和公开支持状态。

**接口**　`SearchTrending({ sources, scrollRef, onSelect }: { sources: readonly InstalledPlugin[]; scrollRef: RefObject<HTMLDivElement | null>; onSelect(term: string): void }): React.JSX.Element | null`。只由空闲的搜索页挂载，`onSelect` 走任务 1 的提交入口。

- [ ] **写热搜回归。** 让 60 份夹具支持 `search.trending`，热词包含来源编号。在 390 × 844 的首屏记下请求列表，滚动至第 59 源的分栏再确认其热词可用。分别在热搜回包尚未交付时提交查询及切到另一个单选范围，核对取消请求并交付旧回包，确认当前界面只含当前来源的热词。覆盖点击热词走同一队列、清空回搜索页、单选片源联想。

  ```js
  assert(firstViewportTrendingIds.length < 60);
  assert(!firstViewportTrendingIds.includes("fixture.aggregate-59"));
  assert(cancelledRequestIds.has(heldTrendingRequestId));
  assert.equal(await page.getByRole("button", { name: heldTrendingTerm, exact: true }).count(), 0);
  ```

- [ ] **跑失败用例。** `pnpm test:plugins --aggregate-search` 应观察到打开搜索页即读取远处热搜片源。
- [ ] **实现热搜分栏。** 只有声明 `search.trending` 的片源进入分栏。用 `.refined-search-scroll` 作为观察根，在分栏靠近可视区后通过 `readSearch` 读取，继续复用短期缓存。未读取的分栏用轻量占位提供观察目标。源范围变化及分栏卸载时取消旧请求，迟到结果按当前范围丢弃。复用原有热搜标题和热词按钮呈现。
- [ ] **核对手机上的整轮表现。** 同一手机用 60 源夹具分别跑基线和候选，从冷启动开始搜完整轮，并在搜索中滚动、打开结果和返回。另跑一轮在中途改词，检查旧结果未混入。记录设备型号、构建、首个可操作结果时间、长任务和峰值内存。分别记录在途查询和已唤醒的运行时数量，测试宿主可用 `list` 结果中的 `ready` 状态核对驻留。整轮完成后仍能输入、打开和返回。若模拟器参与验证，设备交互走 Device 面板绑定的 `agent-device`，验收记录区分模拟器和手机。仍有卡死时沿观测到的瓶颈继续诊断。 [Android 构建与验证](../../DEVELOPMENT.md#本地开发)
- [ ] **同步公开资料并重跑验收。** 在 06 §17.1 和 08 §5、§9 写明自动覆盖、有限并发、按需翻页、热搜和封面。核对 03 §3 的调度说明、实现进度与公开支持状态，按实测更新。运行 `pnpm test:plugins --aggregate-search`、`pnpm test:plugins --desktop-remote-navigation`、`pnpm build`、`pnpm docs:build` 和 `pnpm docs:test`，以退出 0 及报告断言为通过。检查报告和 Git 状态后清理本轮临时测试产物。
- [ ] **提交。** `git commit -m "perf(search): load trending near the viewport"`。暂存本任务代码、回归和实际更新的公开资料，与前三个提交一起交付。
