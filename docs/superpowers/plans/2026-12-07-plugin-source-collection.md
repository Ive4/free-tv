# 多格式插件来源聚合导入 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在 FreeTV 粘贴 GitHub 仓库首页或任意站点的 HTTPS 聚合清单地址，一次读取、选装和订阅多份 HPP、TVBox、Kazumi、Miru 来源。

**Architecture:** Rust 分发层识别 `collection.json`，按声明的类型用现有导入器展开子来源。预览携带组信息和原来源匹配信息，React 在同一个入口呈现选择、安装进度和订阅刷新。集合订阅保存在宿主本机，独立的 `free-tv-plugins` 仓库托管自己的文件并引用可分享的第三方地址。

**Tech Stack:** Rust、Tauri IPC、serde、QuickJS 宿主、React、TypeScript、Playwright、GitHub。

**Spec:** [多格式插件来源聚合导入设计](../specs/2026-12-07-plugin-source-collection-design.md)，设计提交 `0cf9365`。

## Global Constraints

- 根文件为 `collection.json`。必需字段为 `format`、`version`、`name`、`sources`，其中 `format` 固定为 `freetv-collection`，`version` 为整数 `1`。
- 首版适用于可直接读取的 HTTPS 地址。`sources[].type` 选用 `hpp`、`tvbox`、`kazumi` 或 `miru`，`url` 可为绝对 HTTPS 地址或相对路径。宿主展开一层来源。
- `sources[].include` 是可选的非空插件 ID 数组。省略时收录该来源的全部可导入项，上游缺失的指定 ID 单独提示。同一类型与地址登记一次。
- 根清单限 1 MiB、最多 500 个来源。各子来源沿用原格式限制，整次预览沿用自动识别批次的 2,000 条上限和现有暂存字节预算。
- 源地址和文件地址均走宿主的匿名分发下载。相对路径按含有该引用的文件最终响应地址解析，绝对 HTTPS 引用沿用清单填写的原始地址作为来源身份。
- 聚合订阅保存在本机，WebDAV v3 按现有格式同步具体已安装的插件及其子来源。
- 执行前按 AGENTS.md 第 7.2 节读取总览、实现范围、公开状态及相关完整章节，跟进涉及的直接引用。使用仓库已有依赖和测试入口。客户端与公开资料作为同一提交组交付。 [AGENTS.md](../../../AGENTS.md) · [总览](../../plugin-protocol/README.md) · [实现范围](../../plugin-protocol/IMPLEMENTATION.md) · [公开状态](../../developers/status.md) · [01 文件与导入](../../plugin-protocol/01-plugin-file.md) · [03 宿主规则](../../plugin-protocol/03-host-rules.md) · [07 兼容](../../plugin-protocol/07-ecosystem.md) · [08 宿主界面](../../plugin-protocol/08-frontend.md)

## Review Focus

- 原始 TVBox 地址带查询参数，根清单和子清单先后重定向。相对文件应按两次最终地址定位，已装插件应继续匹配原 ID。任务 1 的 `collection_preserves_origin_and_redirect_bases` 覆盖。
- 自带 Miru 索引的仓库缺少 `collection.json`。探测收到 404 时应继续既有读取，403 和取消应保留各自结果。任务 1 的 `collection_github_probe_only_falls_back_on_404` 覆盖。
- 来源清单部分条目下架或碰到当前宿主未知的类型。缺项和读取错误应可定位，其他组应仍可安装。任务 1 的 `collection_isolates_failures_and_limits` 覆盖。
- WebDAV v3 覆盖备份里恰好有一条同址的旧格式订阅。设备上的聚合订阅应仍能刷新。任务 2 的 `collection_survives_v3_overwrite` 覆盖。
- 刷新时，已装来源版本未变，另一来源却提供同 ID 的较高版本。默认选择应留给用户决定。任务 3 的 `testPluginCollection` 覆盖。

---

## 文件职责

| 路径 | 职责 |
| --- | --- |
| `src-tauri/crates/hpp/src/distribution_collection.rs` | 根清单校验、GitHub 首页映射、子来源地址解析。 |
| `src-tauri/crates/hpp/src/{distribution,manager,ipc}.rs` | 自动识别、逐源展开、预览元数据和安装前的 ID 冲突校验。 |
| `src-tauri/crates/hpp/src/{updater,plugin_sync}.rs` | 集合订阅持久化与刷新、WebDAV v3 的导入和导出范围。 |
| `src-tauri/crates/hpp/tests/{distribution,plugin_sync}.rs` | 真实宿主导入和备份回归，复用合成来源及本地网络夹具。 |
| `src/plugins/{PluginDistribution.tsx,updateClient.ts,plugins.css}` | 分组预览、互斥选择和订阅交互。 |
| `scripts/test-plugin-collection.mjs`、`scripts/test-plugins.mjs` | 通过现有 stdio IPC 运行浏览器和 QuickJS 联调。 |
| `docs/plugin-protocol/{01-plugin-file,08-frontend,IMPLEMENTATION}.md`、`docs/developers/{distribution,status,testing}.md` | 公开清单格式、操作、支持状态和验证命令。 |
| 独立仓库 `free-tv-plugins/collection.json`、`free-tv-plugins/sources/` | 发布选定的源码、规则和第三方链接。 |

### Task 1: 宿主读取与安装混合来源

**Files**

- Create `src-tauri/crates/hpp/src/distribution_collection.rs`
- Modify `src-tauri/crates/hpp/src/distribution.rs` `detect_kind`、`load_import_document`、`preview_input`、`Distribution::stage`、`apply_import`
- Modify `src-tauri/crates/hpp/src/manager.rs`、`src-tauri/crates/hpp/src/ipc.rs`
- Test `src-tauri/crates/hpp/tests/distribution.rs` 和分发模块单测

**Interfaces**

- Consumes `PluginManager::load_import_document(&self, location: &str, kind: Option<ImportKind>, cancel: &CancellationToken) -> Result<Document>`、`import_list`、`candidates`、`apply_import`。
- Produces `pub(crate) enum PreviewMode { Auto, Source(ImportKind), Collection }` 和 `pub(crate) async fn preview_input(&self, mode: PreviewMode, input: ImportInput, request_id: &str) -> Result<ImportPreview>`。现有 `preview_import(kind, locations, request_id)` 包装 `Source(kind)`。`distribution.preview` 仍接收 `auto` 或四个具体类型，`Collection` 供 GitHub 聚合探测成功与任务 2 的刷新使用。
- Produces `ImportPreview.groups: Vec<ImportSourceGroup>`，其中 `ImportSourceGroup { id: String, name: String, location: String }`。`ImportItem` 增加 `group_id: Option<String>` 和 `matches_installed_origin: Option<bool>`。IPC 对应 `groups`、`groupId`、`matchesInstalledOrigin`，无分组时省略附加字段。

- [ ] **Step 1 先写宿主失败测试。** 在现有 `server()` 与 `ipc::dispatch` 上加以下用例。生产 HTTPS 规则与现有 `Some(false)` / `--relaxed` 回环测试模式分别断言。

| 测试 | 夹具与关键断言 |
| --- | --- |
| `collection_preserves_origin_and_redirect_bases` | 根地址重定向到 `/root/collection`，相对 HPP 列表再跳到 `/real/list`，脚本实际来自 `/real/plugin.js`。同时包含 TVBox、Kazumi、Miru 及第二个 HPP 来源。`assert_eq!(preview["groups"].as_array().unwrap().len(), 5);` 读取时 HPP 和 Miru 脚本 GET 为 0，应用选择后只取所选。TVBox 和 Kazumi 子来源各与普通地址入口对比 `assert_eq!(collected_plugin_id, direct_plugin_id);`，原始地址保留查询参数。 |
| `collection_github_probe_only_falls_back_on_404` | 在分发模块单测中对 `github_collection_url("https://github.com/Ive4/free-tv-plugins/")` 断言 `Some("https://raw.githubusercontent.com/Ive4/free-tv-plugins/HEAD/collection.json".into())`。用回环夹具调用真实仓库探测分支，404 后读取旧 Miru 索引，403 和取消时原入口的请求计数为 0。 |
| `collection_isolates_failures_and_limits` | 包含两个同型地址、一个未知类型、一个返回 404 的来源和带 `include` 的来源。断言同类型同址只读取一次，缺失 ID 有错误行，未包含的 ID 不在预览，有效组仍会安装。断言 `1_048_577` 字节、`501` 个子来源和 `version: 2` 均在展开前报错。合法空清单返回空预览。 |
| `collection_resolves_https_sources` | 在分发模块单测断言 `collection_source_url("https://lists.example/root/config", "https://other.example/feed?key=one", false).unwrap() == "https://other.example/feed?key=one"`。断言相对路径按 HTTPS 基址拼接，`http://other.example/feed` 和 `file:///tmp/feed` 返回地址错误。 |
| `collection_respects_batch_cap_and_cancel` | 用多份合成列表断言 509 条预览可读取，2,001 条返回 `INVALID_ARGUMENT`。在延迟来源下载时调用现有取消入口，断言 `CANCELLED` 且后续组未发请求。 |
| `collection_rejects_two_selected_candidates_with_one_id` | 两份 HPP 列表均提供 `fixture.source`。已安装第一份时 `assert_eq!(row_a["matchesInstalledOrigin"], true);`。提交两个候选 key 得到 `INVALID_ARGUMENT`，插件版本与来源保持在本次提交前的值，可沿同一 token 重新提交一个候选。 |

- [ ] **Step 2 运行失败测试。** `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --lib collection_` 和 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test distribution collection_`。预期新增测试因聚合识别或接口尚未实现而失败。
- [ ] **Step 3 实现根清单与地址边界。** 在新模块提供 `pub(super) fn parse_collection(value: Value, byte_len: usize) -> Result<CollectionManifest>`、`pub(super) fn github_collection_url(location: &str) -> Option<String>` 和 `pub(super) fn collection_source_url(base: &str, reference: &str, allow_loopback_http: bool) -> Result<String>`，由 `manager.rs` 声明模块。`CollectionManifest { name: String, sources: Vec<CollectionSource> }`，`CollectionSource { kind: String, url: String, include: Option<Vec<String>> }` 的 `kind` 对应 JSON `type`。用 `Url` 映射 HTTPS GitHub 双路径段首页和尾部斜杠到 raw `HEAD/collection.json`，按原格式处理其他路径。HTTP 仅供现有显式宽松模式下的回环夹具使用。
- [ ] **Step 4 识别和读取聚合入口。** 在 `distribution.rs` 提供 `fn detect_document(document: &Document) -> Result<DetectedImport>`，用 `DetectedImport::{Source(ImportKind), Collection(CollectionManifest)}` 区分已识别的输入。解析 JSON 后先检查聚合标记，原有 Miru 探测使用具体来源分支。实现 `load_repository_collection(&self, repository_url: &str, manifest_url: &str, cancel: &CancellationToken) -> Result<(String, Document)>`，成功时返回清单 URL 和文档，探测 404 时走既有入口。缓存和普通分发下载的 HTTP 错误携带 `details.status`，沿用 `NETWORK` 及中文错误消息。集合入口验证 HTTPS 地址和聚合标记。
- [ ] **Step 5 展开为分组预览。** 实现 `collection_candidates(&self, document: &Document, manifest: CollectionManifest, cancel: &CancellationToken) -> Result<(Vec<ImportSourceGroup>, Vec<Candidate>)>`，按声明类型经 `load_import_document → import_list → candidates`，再按 `include` 保留所选 ID。空的 `include` 按该来源错误展示。按组转换非取消错误，同批的聚合和普通地址共享记录数与暂存字节预算。候选的组名用子清单名称，单文件用候选名，读失败用源地址。含聚合项的批次为全部有效候选计算来源匹配，复用 `transfer_kind` 归类，比较 `origin.manifest` 或 `origin.location`，旧索引只有 `source` 时比较该地址。
- [ ] **Step 6 校验安装选择。** 在 `apply_import` 中检查包含聚合项的预览，消费 token 前拒绝选中多个同 ID 候选。
- [ ] **Step 7 验证宿主。** 重跑 Step 2 的两个命令，再运行 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test distribution --test miru`，预期新增与旧用例均通过，核对测试输出中实际运行了新增用例。
- [ ] **Step 8 提交。** 暂存本任务列出的 Rust 文件并提交 `feat(plugins): preview and install source collections`。

### Task 2: 集合订阅与 WebDAV v3

**Files**

- Modify `src-tauri/crates/hpp/src/{distribution,manager,updater,plugin_sync}.rs`
- Test `src-tauri/crates/hpp/tests/{distribution,plugin_sync}.rs`、`src-tauri/crates/hpp/src/updater.rs`

**Interfaces**

- Consumes `PreviewMode::Collection`、`preview_input`、`github_collection_url` 和既有 `subscriptions.save` / `subscriptions.refresh`。
- Produces `pub enum SubscriptionKind { Hpp, TvBox, Kazumi, Miru, Collection }`，以小写字符串序列化。`impl From<ImportKind> for SubscriptionKind`，`fn import_kind(self) -> Option<ImportKind>` 返回具体子来源类型。`SubscriptionPreview.kind: SubscriptionKind` 和 `Subscription.kind: Option<SubscriptionKind>` 保留旧字段形态，新增字符串值 `collection`。

- [ ] **Step 1 写失败测试。** 用 `collection_subscription_refreshes_new_and_newer_items` 保存根订阅，重启后把 `fixture.source` 从 `1.0.0` 改为 `1.1.0` 并加入 `fixture.new`。按 ID 找到刷新结果里的 `existing` 和 `added`，再把根换成普通 HPP 列表，得到 `wrong_format`。在 updater 单测 `collection_subscription_deduplicates_github_alias` 用 GitHub 首页和 raw HEAD 地址分别保存，比较两次保存后的订阅 ID。在同步模块单测 `collection_v3_capture_excludes_aggregate_root` 序列化 `LocalConfiguration::capture(..., true)` 的内容为 `backup`，夹具包含两个订阅和一个已装子来源。在真实 WebDAV 回归 `collection_survives_v3_overwrite` 通过带 `backupPassword` 的 sender 写入加密 v3，备份保留同址普通订阅。receiver 先保存同址聚合订阅，分别合并及覆盖，检查两次应用后的 `state` 和刷新结果。

  ```rust
  assert_eq!(existing["version"], "1.1.0");
  assert_eq!(existing["installedVersion"], "1.0.0");
  assert!(added["installedVersion"].is_null());
  assert_eq!(wrong_format["items"][0]["error"]["code"], "INVALID_ARGUMENT");
  assert_eq!(saved.subscriptions.len(), 1);
  assert_eq!(saved.subscriptions[0].id, first_id);
  assert_eq!(backup["version"], 3);
  assert_eq!(backup["subscriptions"], json!([{ "location": ordinary_url, "kind": "hpp" }]));
  assert_eq!(backup["plugins"]["fixture.source"]["source"]["location"], child_url);
  assert_eq!(same_address_subscriptions.len(), 1);
  assert_eq!(same_address_subscriptions[0]["kind"], "collection");
  assert!(refreshed["items"][0]["error"].is_null());
  ```

- [ ] **Step 2 运行失败测试。** 执行 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --lib collection_`、`cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test distribution collection_subscription`、`cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test plugin_sync collection_survives_v3_overwrite`。预期新增用例失败在新订阅类型、合并或刷新。
- [ ] **Step 3 按根清单保存并刷新。** 聚合预览只生成一个根订阅，规范化 GitHub 首页与同一 raw HEAD 清单地址，复用现有 updater 落盘。根订阅走 `PreviewMode::Collection`，普通订阅和旧记录沿用各自的来源识别。已装插件继续携带具体子来源，单项检查更新仍按 `update_origin` 读取子来源或 `meta.updateUrl`。
- [ ] **Step 4 保留 v3 兼容。** `RemoteSource.kind` 继续使用 `ImportKind`。本机生成同步快照时只映射具体类型和既有旧记录，应用合并或覆盖时聚合订阅优先保留同址记录。`commit_sync_subscriptions` 的原子写入和失败回滚覆盖该路径。
- [ ] **Step 5 验证订阅与备份。** 重跑 Step 2，再运行 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test plugin_sync`，预期通过现有 v1–v3、合并、覆盖和回滚断言。
- [ ] **Step 6 提交。** 暂存本任务列出的 Rust 文件并提交 `feat(plugins): persist and refresh collection subscriptions`。

### Task 3: 插件中心和公开文档

**Files**

- Modify `src/plugins/{PluginDistribution.tsx,updateClient.ts,plugins.css}`
- Create `scripts/test-plugin-collection.mjs`
- Modify `scripts/test-plugins.mjs`、`docs/plugin-protocol/{01-plugin-file,08-frontend,IMPLEMENTATION}.md`、`docs/developers/{distribution,status,testing}.md`

**Interfaces**

- Consumes `ImportPreview.groups?`、`ImportItem.groupId?`、`ImportItem.matchesInstalledOrigin?` 与既有 `distribution.preview`、`distribution.apply`、`subscriptions.save`、`subscriptions.refresh`。
- Produces `type SubscriptionKind = ImportKind | "collection"`，`function defaultImportKeys(preview: ImportPreview | null, changedOnly: boolean): string[]`，浏览器回归入口 `--collection-import`。

- [ ] **Step 1 写失败浏览器测试。** 在 `test-plugin-collection.mjs` 导出 `async function testPluginCollection({ page, dispatch, base, distributionFiles, report })`，由 `test-plugins.mjs` 的 `--collection-import` 分派。复用既有 Loopback HTTP 夹具和真实宿主。断言聚合预览出现具名组，故障组有错误，唯一项默认勾选。放入两个同 ID 候选，在安装其中之一后重新预览，选中同行而非另一个来源。刷新时让另一来源版本更高且已装来源版本不变，断言冲突两行都未默认勾选。手动从一行切换到另一行后仅后一行勾选。保存一次得到一个 `collection` 订阅，修改正常来源后验证新增项和同来源升级项默认勾选。

  ```js
  assert.equal(await preview.getByRole("group", { name: "来源甲" }).count(), 1);
  assert.equal(await uniqueItem.isChecked(), true);
  assert.equal(await currentSourceItem.isChecked(), false); // 刷新后，原来源没有新版本
  assert.equal(await otherSourceItem.isChecked(), false);
  await currentSourceItem.check();
  await otherSourceItem.check();
  assert.equal(await currentSourceItem.isChecked(), false);
  assert.equal(await otherSourceItem.isChecked(), true);
  const { value: state } = await dispatch({ action: "updates.state", params: {} });
  assert.deepEqual(state.subscriptions.map(({ kind }) => kind), ["collection"]);
  assert.equal(await addedItem.isChecked(), true);
  assert.equal(await updatedItem.isChecked(), true);
  ```
- [ ] **Step 2 运行失败浏览器测试。** `pnpm test:plugins --collection-import`。预期失败在分组、默认选择或互斥选择断言。
- [ ] **Step 3 实现分组预览与选择。** 在 `PluginDistribution.tsx` 使用现有输入和按钮，按 `groups` 为集合行渲染带名称的 `fieldset`。辅助信息沿用现有错误与安装版本。`defaultImportKeys` 先按有效行的 ID 分桶，再决定选中项。单一候选按现有版本过滤，有歧义时只默认选唯一的原来源候选，原来源未更新时刷新后交给用户择一。手动勾选同 ID 的另一行时替换该 ID 的选择。全选复用冲突决策，旧预览沿用平铺选择。`updateClient.ts` 只在订阅类型引入 `collection`，现有导入类型选择仍是四种来源和自动识别。用 `plugins.css` 的现有间距与反馈样式实现分组。
- [ ] **Step 4 同步公开文档。** 01 章写根清单字段、外部 HTTPS、相对路径、限制和身份语义。08 章写导入、分组、刷新和本机聚合订阅。更新实现范围、支持状态、分发指南和测试命令。公开示例使用虚构 HTTPS 地址。
- [ ] **Step 5 验证客户端和文档。** `pnpm test:plugins --collection-import`、`node scripts/test-plugins.mjs --import-auto`、`node scripts/test-plugins.mjs --plugin-sync`、`pnpm build`、`pnpm docs:build`、`pnpm docs:test`。预期三组浏览器回归、TypeScript 构建和文档检查通过，记录对应报告。实际测试级别按宿主、浏览器或设备分别写入支持状态。
- [ ] **Step 6 提交。** 暂存本任务的前端、测试与公开文档，提交 `feat(plugins): add grouped collection import to the plugin center`。
- [ ] **Step 7 核对文档发布。** 如果执行请求包含源码发布，推送后按 AGENTS.md 第 7.5 节对对应提交运行 Developer documentation 工作流，确认运行成功并核对线上受影响的页面。

### Task 4: 准备并验收独立插件仓库

**Files**

- Create `free-tv-plugins/collection.json`
- Create `free-tv-plugins/sources/kazumi/local.json`，用于收录经确认可分发的本地规则
- 按选定的自有 HPP 文件增加 `free-tv-plugins/sources/hpp/manifest.json` 及其对应脚本

**Interfaces**

- Consumes 本机 %APPDATA% 下 `com.freelove.player/hpp/index.json`、已选插件的 `<id>/plugin.js` 和任务 1–3 完成的集合入口。
- Produces 可供 FreeTV 直接读取的根清单、按原始地址分组的远程来源以及可分发的本地文件。

- [ ] **Step 1 生成本地迁入清单。** 从索引读 `meta.id`、`meta.version` 和 `origin`。以 `origin.manifest ?? origin.location` 与具体来源类型归组，`tvbox-js` 映射 `tvbox`。远程伙伴来源用原 HTTPS 地址和选装 ID 的 `include`。记录实际数量，准备工作使用本机临时清单。
- [ ] **Step 2 写入独立仓库文件。** 根清单字段按设计稿。自有脚本按 `meta.id` 和版本生成标准 HPP 子清单。参考 `kazumi::from_code`，对选定本地规则读取适配脚本第二行的 JSON 字符串并解码为规则对象，写入本地 JSON 规则数组。用原始地址核对远程 TVBox 和 Kazumi ID，对本地规则记录旧 ID 到新条目的对应关系供验收使用。
- [ ] **Step 3 验证待发布内容。** 用既有 `dev_host --relaxed` 在临时数据目录运行，通过回环地址提供本地仓库文件。预览并安装选中来源，逐组核对候选 ID、失败条目和可更新项。检查拟发布的文件清单只包含选定源码、规则及可分享链接。
- [ ] **Step 4 提交独立仓库。** 在 `free-tv-plugins` 中暂存清单和选定文件，提交 `chore: add the initial FreeTV source collection`。
- [ ] **Step 5 发布已核对的文件。** 执行请求包含发布授权时，建立或使用用户账号下的 `free-tv-plugins` 仓库，将已核对的提交推送到默认分支。
- [ ] **Step 6 验证线上入口。** 发布后用 FreeTV 分别读取仓库首页和 raw `HEAD/collection.json`，核对同一预览、一次批量安装及单条订阅。使用可用的已授权样本验证非 GitHub HTTPS 清单。记录实际可读取和安装的条目及读取失败的上游来源。
