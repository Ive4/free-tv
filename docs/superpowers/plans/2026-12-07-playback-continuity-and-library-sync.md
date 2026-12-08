# 已关联片源续播与 WebDAV 片库同步实施计划

> 执行时用 executing-plans skill。先让同一分集的失败续播可验证，再同步续播记录与片库操作。

**目标**

播放遇到失败时从已关联片源继续，多台设备同步用户最新的观看、收藏和追更操作。

**架构**

播放器复用现有来源关联及季集匹配，读取正在观看的位置。宿主把片库修改和版本原子落盘，经已有 WebDAV 条件读写合并并发变化。

**技术栈**

React、TypeScript、Rust HPP 片库、现有 WebDAV 客户端和本地加密备份能力。

**需求基准**

[续播与片库](../specs/2026-12-07-free-tv-media-expansion-design.md#续播与片库) · [原有续播路线](../specs/2026-12-06-phone-tv-playback-handoff-design.md) · [总计划](2026-12-07-free-tv-media-expansion.md)

## 全局约束

- 片库继续按现有提供者、条目、播放列表、分集身份储存。切换后沿用可靠匹配与既有进度优先级。
- 回退只尝试已关联的同一作品。跨上游和播放列表的数据有冲突时，界面提供具体分集选择。
- WebDAV 同步先接续播进度，再接收藏和追更。同步对象与现有插件配置备份分别命名。
- 协议、宿主校验、公开类型、示例、开发指南和公开支持状态随受影响任务一起交付。涉及公开资料时运行 `pnpm docs:build` 和 `pnpm docs:test`。

## 重点核对

| 场景 | 断言 | 测试所属任务 |
| --- | --- | --- |
| 恢复候选在另一个播放列表的分页里 | 真实季集匹配后从故障位置起播 | 1 · `linked_source_resumes_paginated_episode` |
| 候选有两个季集相同但不同版本的分集 | 出现选集入口；后台未切换 | 1 · `ambiguous_linked_source_asks_for_episode` |
| 第二设备在另一设备上传时从头看 | 用户较新的操作同步为零秒 | 2 · `concurrent_restart_at_zero_survives` |
| 用户在 WebDAV 请求期间又在本地暂停 | 回到界面看到新位置，下次同步可上传 | 2 · `write_back_preserves_local_change_during_sync` |
| 一个设备取消收藏，另一个同时追更 | 两个操作都传播，旧备份重读不会复活收藏 | 3 · `independent_flags_and_deletions_converge` |

## Task 1 · 从已关联片源自动续播

**文件。** 更新 `src/plugins/PluginMediaDetail.tsx`、`src/plugins/sourceMatching.ts`、`src/plugins/SourceSwitcher.tsx`。扩展现有 `scripts/test-plugins.mjs --switch` 的专项。

**接口。** `findLinkedResumeCandidates(input: { current: Episode; linked: LibraryEntry[]; positionSec: number; signal: AbortSignal }): Promise<LinkedResumeResult>` 返回可确认的 `SourceStart`、需选择的候选或无候选。实际请求沿用 `library.sources.get`、已有源详情和选集分页。源内刷新和播放线路失败后才进入该动作。

- [x] 在 `--switch` 构造第 2 季第 4 集从 23 秒播放后地址失效，第二个已关联来源的对应分集在下一页。断言 `linked_source_resumes_paginated_episode` 只打开同季同集，第一个有效解码帧后进度从 23 秒继续。加入两个相同季集的匹配，`ambiguous_linked_source_asks_for_episode` 断言没有开始新会话。再覆盖当前保存位置为零和切集后取消旧回退。
- [x] 跑 `pnpm test:plugins --switch`，确认自动回退或需选择结果尚未发生。
- [x] 复用 `matchedSourceEpisode` 的季集判断，在分页完整或已证明唯一时产生目标。逐个尝试已关联来源，每个候选至多一次。对登录、锁定和无法对应的结果使用已有提示与换源控件。切换前保存旧进度，新会话收到本次续播位置，成功后更新相应来源记录。
- [x] 重跑 `pnpm test:plugins --switch`、`node scripts/test-playback-state.mjs`、`pnpm build`。按 06、08、09 章核对实际故障与取消行为，更新受影响公开资料并检查文档。
- [x] 提交 `feat(playback): resume from an associated source after failure`。

## Task 2 · WebDAV 同步续播进度

**文件。** 新建 `src-tauri/crates/hpp/src/library_sync.rs`、`src-tauri/crates/hpp/tests/library_sync.rs`，更新 `src-tauri/crates/hpp/src/library.rs`、`src-tauri/crates/hpp/src/webdav.rs`、`src-tauri/crates/hpp/src/ipc.rs` 与 `src/plugins/LibraryPage.tsx`。沿用 `src-tauri/src/webdav_credentials.rs` 的连接凭据。

**接口。** 本地 `Library::sync_snapshot() -> LibrarySyncSnapshot` 与 `Library::apply_sync(records) -> Result<LibrarySyncReport>`。每项操作按现有片库键使用 `revision { timeMs, sequence, deviceId }`。设备观察远端版本后更新自己的版本时钟。同步调用 `library.sync.run({ direction: "merge" })` 复用 WebDAV `test/read/write`，使用独立远端对象 `library-v1.sync` 和已有认证加密格式。

- [x] 写 `concurrent_restart_at_zero_survives`。两个真实宿主指向同一内存 WebDAV，以旧 ETag 同时上传，先写位置 70，再由较新操作写位置 0；第二次合并后 `assert_eq!((phone_position, tv_position), (0.0, 0.0))`。写 `write_back_preserves_local_change_during_sync`，阻塞 PUT 响应时本地写 95，断言网络返回后仍为 95、再次同步可见 95。覆盖错密码和无强 ETag 且远端已有对象的情况。
- [x] 跑 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test library_sync`，确认缺少片库同步入口导致失败。
- [x] 从现有 `progress.set`、历史删除动作写入修订和删除标记。同一键按修订合并，旧片库用现有 `updatedAt` 作为首次导入的顺序证据。远端创建使用 `If-None-Match: *`，更新使用已读 ETag。对 412 仅在一次同步范围内重新读取合并并有界重试。写回远端结果时与本地最新状态重新合并，避免网络等待挡住交互。
- [x] 接上片库同步开关与手动同步动作。开启后在应用恢复联机或进入片库时合并，单实例同一时间只发起一个片库同步。失败时保留待同步版本，状态按上次成功和当前原因展示。
- [x] 跑 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test library_sync --test content_library --test plugin_sync`、`pnpm build`，同步公开片库与 WebDAV 支持说明并验证文档。
- [x] 提交 `feat(library): synchronize playback progress through WebDAV`。

## Task 3 · WebDAV 同步收藏和追更

**文件。** 更新 `src-tauri/crates/hpp/src/library.rs`、`src-tauri/crates/hpp/src/library_sync.rs`、`src/plugins/LibraryPage.tsx`、`src-tauri/crates/hpp/tests/library_sync.rs`、`scripts/test-plugins.mjs` 和状态/开发资料。

**接口。** 在 `LibrarySyncSnapshot` 加入按现有条目身份及字段分别建版本的收藏和追更操作。追更已读集或待跟踪基线随其各自现有标识合并。删历史、取消收藏和取消追更有独立删除标记。

- [x] 写 `independent_flags_and_deletions_converge`。A 取消收藏、B 开启追更、C 以滞后快照重新上线，合并后期望 `favorite=false`、`tracking=true`，另一设备新进度原样保存。断言取消追更不删除收藏或观看记录，缺少新增字段的旧同步快照可继续同步进度。
- [x] 跑 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test library_sync`，确认新增操作未被同步。
- [x] 复用任务 2 的版本合并，每个字段独立消解并发，保留跨设备传播删除所需记录。追更角标按当前数据和已读状态重新计算。把冲突、失败和成功输出接到现有片库状态。
- [x] 增加 `pnpm test:plugins --library-sync`，用两个真实宿主和同一 WebDAV 夹具触发离线、重连、同步后看片库页面。重跑任务 2 的 Rust 专项，执行新增浏览器专项及公开文档检查。
- [x] 提交 `feat(library): synchronize favorites and tracking through WebDAV`。
