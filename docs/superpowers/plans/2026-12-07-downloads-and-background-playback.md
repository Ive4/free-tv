# 离线下载与后台播放实施计划

> 执行时用 executing-plans skill。每类下载验证分段、失败及离线状态，后台播放验证原生接管与前台恢复。

**目标**

让用户可以暂停、恢复、删除并离线观看下载节目，锁屏或切到其他应用后继续使用受支持的播放路径。

**架构**

宿主下载队列持久化逻辑资源和已校验的下载边界，完成后以应用本地媒体会话播放。原生后台控制器按同一媒体会话版本接管，沿用同一播放位置和进度身份。

**技术栈**

Rust、Tokio、Torrent Player 引擎、HPP 媒体会话、Android Media3、iOS AVFoundation、React。

**需求基准**

[下载、后台与诊断](../specs/2026-12-07-free-tv-media-expansion-design.md#下载后台与诊断) · [BT 播放计划](2026-12-07-in-app-bittorrent-and-open-media.md) · [播放兼容性](2026-12-07-playback-compatibility.md) · [总计划](2026-12-07-free-tv-media-expansion.md)

## 全局约束

- 保持 FreeTV 的 Rust 1.91 基线、Android API 24 与已维护的 Android ABI 构建。各端按真实运行结果声明新增播放能力。
- 播放优先于下载。播放器和显式保存的下载各持有自己的消费引用，取消或释放其中一个引用时保留仍活跃的另一方。
- HTTP、HLS、DASH 及 BT 下载均按实际资源实体校验后提交。片库和下载身份沿用宿主的作品、分集、线路、文件索引及媒体会话约定。
- 协议、宿主校验、公开类型、示例、开发指南和公开支持状态随受影响任务一起交付。涉及公开资料时运行 `pnpm docs:build` 和 `pnpm docs:test`。

## 重点核对

| 场景 | 断言 | 测试所属任务 |
| --- | --- | --- |
| 宿主重启时有一个重复点击的下载和未完成对象 | 队列只有一项，恢复时沿已确认的进度继续 | 1 · `download_queue_restarts_without_duplicate_jobs` |
| 下载中刷新到强 ETag 不同的新实体 | 旧字节不会出现在新文件中 | 2 · `download_restarts_after_entity_change` |
| DASH/HLS 中途取消或还有缺失的初始化段 | 离线状态保持未完成，完成后才可断网打开 | 2 · `offline_package_requires_every_resource` |
| 关闭 BT 播放时同一文件正在显式保存 | 下载消费者继续，播放缓冲释放 | 3 · `torrent_download_survives_player_release` |
| 旧的后台接管回执在用户切集之后返回 | 新分集保留，界面与系统控件使用新会话 | 4 · `late_background_snapshot_does_not_replace_current_media` |

## Task 1 · 下载队列、状态与界面

**文件。** 新建 `src-tauri/crates/hpp/src/downloads.rs`、`src-tauri/crates/hpp/tests/downloads.rs`、`src/plugins/DownloadsPage.tsx`。更新 `src-tauri/crates/hpp/src/ipc.rs`、`src-tauri/crates/hpp/src/manager.rs`、`src/plugins/PluginMediaDetail.tsx`、`src/plugins/LibraryPage.tsx` 及应用导航。

**接口。** `download.add({ sessionId, version }) -> DownloadItem`、`download.list`、`download.pause/resume/remove({ id })`、`download.open({ id }) -> PreparedMedia`。队列身份来自已选逻辑内容及实际线路或 BT 文件，`DownloadItem.state` 为 `queued | running | paused | failed | complete`。

- [x] 写 `download_queue_restarts_without_duplicate_jobs`。同一会话点两次保存，预期 `items.length == 1`；下载读到一半时退出，重开后完整文件尚不可播放，恢复从已提交的边界进行。删除正在执行的条目时先取消其任务，再清掉该条目专属的临时文件。
- [x] 跑 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test downloads`，确认队列和重启入口缺失。
- [x] 用既有原子落盘机制保存版本化队列，单项状态变更和资源引用一致提交。调度让位于现有播放优先级，暂停或删除后终止待执行的上游读取。界面显示队列进度与真实失败原因，复用已有播放器打开已完成项。
- [x] 加入 `scripts/test-plugins.mjs --downloads`，覆盖重复保存、暂停、删除、列表与离线打开按钮。执行 Rust 专项、`pnpm test:plugins --downloads` 和 `pnpm build`。
- [x] 提交 `feat(downloads): persist and manage offline downloads`。

## Task 2 · 下载 HTTP、HLS、DASH 和本地媒体

**文件。** 新建 `src-tauri/crates/hpp/src/downloads/http.rs`、`src-tauri/crates/hpp/src/downloads/segments.rs`。更新 `src-tauri/crates/hpp/src/downloads.rs`、`src-tauri/crates/hpp/src/media.rs`、`src-tauri/crates/hpp/src/media/refresh.rs`、`src-tauri/crates/hpp/tests/downloads.rs`。

**接口。** `DownloadJob::transfer(cancel) -> Result<StoredMedia>`。普通视频以强验证器、总长与已持久化偏移恢复；HLS/DASH 的 `StoredMedia` 按选定的有限媒体表示保存清单、初始化、片段、需要的密钥及选定字幕与音频资源。

- [x] 写 `download_restarts_after_entity_change` 与 `offline_package_requires_every_resource`。输入夹具 64 KiB，旧实体写入 32 KiB 后返回 403，刷新给出同长度新实体和不同强 ETag，最终验证文件与新实体逐字节一致。断开 HLS/DASH 的最后一个初始化或媒体段，验证未完成的包不可播放；补齐后令上游全部不可达仍可起播和拖动。
- [x] 跑 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test downloads`，确认 Range 重启和离线依赖断言失败。
- [x] 复用媒体会话的解析器、提供者归属、授权、刷新和传输策略。只有匹配验证器和范围的 HTTP 响应可拼接；地址刷新且无法证明实体连续时重新开始。HLS 和 DASH 用已校验清单获取有限分段集合，保留时间、范围、容器初始化与加密解码所需信息，提交时把清单改写到应用内本地资源。对本地视频用同一有界文件读取路径完成离线保存。
- [x] 重跑 `downloads`、`transport` 和 `pnpm test:plugins --downloads`。用普通视频、HLS 和 DASH 夹具检查断网播放。普通视频验证重启续传和实体变化，分段格式验证包完整性。占用统计在诊断阶段统一验收。同步 HPP 09 章与下载支持状态。
- [x] 提交 `feat(downloads): save and play HTTP HLS and DASH media offline`。

## Task 3 · 保存 BT 文件和续传

**文件。** 新建 `src-tauri/crates/hpp/src/downloads/torrent.rs`，更新任务 1 的下载队列和 [BT 传输适配器](2026-12-07-in-app-bittorrent-and-open-media.md)，扩展 `src-tauri/crates/hpp/tests/downloads.rs` 与 `src-tauri/crates/hpp/tests/torrent_playback.rs`。

**接口。** 存储条目持久化选定的种子元数据或其可恢复引用、内容身份和文件索引。保存任务从同一 `TorrentTransfer` 获取自身消费引用，暂停、恢复和删除按下载作业 ID 操作。

- [x] 写 `torrent_download_survives_player_release`。纯 v2 文件尚未下载完时显式保存，再关闭播放会话，独立消费者继续下载；暂停后重启恢复，从引擎保险的已校验集合继续。当全部下载消费者取消后，临时下载任务释放。重复加入混合种子的同一文件不重复占用保存文件。
- [x] 跑 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test downloads torrent`，确认独立引用或重启恢复尚未生效。
- [x] 用引擎持续校验选中文件，按选定存储标识写入应用离线目录，完成后事务提交并释放临时播控引用。用前台现有播放器打开完成的本地下载字节。
- [x] 重跑 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test downloads --test torrent_playback`、`pnpm test:plugins --downloads` 及公开文档检查。实际验证关闭播放、取消、纯 v2 重启续传和混合种子去重。
- [ ] 锁屏和磁盘空间不足下的队列状态待设备验收。
- [x] 提交 `feat(downloads): preserve selected torrent files for offline viewing`。

## Task 4 · 从原生后台会话接续播放位置

**文件。** 新建 `src-tauri/src/background_playback.rs`、`src-tauri/gen/android/app/src/main/java/com/freelove/player/BackgroundPlaybackService.kt`、`src-tauri/ios-playback/platform/Sources/FreeTvPlayback/BackgroundPlayback.swift` 与对应 Swift 包。更新 `src-tauri/build.rs`、应用的 Android Manifest/Gradle、iOS 配置、`src-tauri/src/lib.rs`、`src/plugins/PluginPlayer.tsx` 和现有设置页面及播控测试。

**接口。** `background_playback_start(input: { sessionId, version, positionSec, rate, paused, sourceId })` 与 `background_playback_finish() -> PlaybackSnapshot`，快照包含同一身份、位置、速度、暂停和错误状态。后端根据会话 ID 产生本地 URL，WebView 界面返回前检查身份和版本。

- [ ] 写 `late_background_snapshot_does_not_replace_current_media`。为第 1 集提交后台接管，用户在前台切至第 2 集时让第 1 集返回旧回执，断言仍留在第 2 集。再验证后台锁屏、系统暂停/恢复、切回前台与原有应用内续播保持同一进度。
- [x] 跑 `node scripts/test-playback-state.mjs`，确认新增生命周期断言失败。
- [x] Android 用 [MediaSessionService](https://developer.android.com/media/media3/session/background-playback) 持有播放器，按播放类型注册前台服务、媒体通知和系统控制。iOS 用本地媒体地址交给 AVPlayer，并按 [Apple 媒体播放配置](https://developer.apple.com/documentation/avfoundation/configuring-your-app-for-media-playback) 接入音频会话和系统命令。应用处在支持路径时由一个播放器持有音频与活动播放引用，回到前台按快照交接。
- [ ] 重跑播放状态、`pnpm build`。按设备面板流程在 Android 和 iOS 实际锁屏及切换应用，检查系统暂停、停止与恢复，验证 Android TV 播放器释放正常。模拟器用绑定的 `agent-device` 操作，最终证据按实际平台记录。
- [x] 提交 `feat(playback): continue supported media in the background`。

播放状态专项通过，包含迟到快照与当前分集身份校验。原生接管复用现有平台插件。Android 以 Activity 停止可见且页面交接为条件，iOS 以实际进入后台为条件。原生播放器在回到前台时交出位置和状态。锁屏、系统控件与设备恢复仍待验收。
