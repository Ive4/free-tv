# 应用内 BT 与打开媒体实施计划

> 执行时用 executing-plans skill。先证明真实引擎和本地媒体会话可播放，再接插件与界面。

**目标**

从磁力链、种子文件、插件返回值或用户手里的视频入口进入 FreeTV 播放器，完成选择、播放、拖动和续播。

**架构**

在 HPP 宿主使用 Torrent Player 的 `wt-core` 处理 BT。将其 `File::new_reader` 接到 FreeTV 的本地 Range 会话。HPP 只声明播放来源，用户输入和原生文件选择从应用入口进入同一资源路径。

**技术栈**

Torrent Player `engine-rs`、Rust、Tokio、Tauri 文件选择、React、HPP、现有 HTTP 媒体会话。

**需求基准**

[应用内 BT 与打开媒体](../specs/2026-12-07-free-tv-media-expansion-design.md#应用内-bt-与打开媒体) · [总计划](2026-12-07-free-tv-media-expansion.md)

## 全局约束

- 引擎固定为 Torrent Player `v2.7.2`（`88b57e520af71564763d824644d8ee0f006d7423`）的 `engine-rs`；保留 MPL-2.0 文件和上游告知。
- 保持 FreeTV 的 Rust 1.91 基线、Android API 24 与已维护的 Android ABI 构建。各端按真实运行结果声明新增播放能力。
- HPP 插件继续在 QuickJS 内返回数据。宿主管理网络、选文件、任务生命周期与播放器。BT 出站遵循应用严格安全模式和已选择的网络路线。
- 协议、宿主校验、公开类型、示例、开发指南和公开支持状态随受影响任务一起交付。涉及公开资料时运行 `pnpm docs:build` 和 `pnpm docs:test`。

## 重点核对

| 场景 | 断言 | 测试所属任务 |
| --- | --- | --- |
| `btmh` 磁力只有 v2 哈希、尚无文件元数据 | 真实引擎获取文件清单和经校验的分片 | 1 · `reads_v1_v2_and_hybrid_swarms` |
| 拖动取消正在等待的 Range 请求 | 只释放该读取者，新范围能读到数据 | 2 · `seek_cancels_only_the_old_reader` |
| 插件让后台抽查和预加载经过 BT 候选 | 范围请求无关的操作者不创建 BT 任务 | 3 · `background_does_not_start_torrent` |
| 用户切集后旧选文件请求到达 | 当前播放对象不变，旧请求不可提交 | 3 · `cancelled_torrent_choice_cannot_open` |
| 选择 Android 文档提供方的文件 | 通过选中的文件描述符读取，Range 的长度与局部响应真实 | 4 · `chosen_local_file_has_real_ranges` |

## Task 1 · 接入引擎并证明三类种子

**文件。** 新建 `src-tauri/vendor/torrent-player/engine-rs/` 快照、`src-tauri/crates/hpp/src/media/torrent.rs` 和 `src-tauri/crates/hpp/tests/torrent_playback.rs`。更新 `src-tauri/crates/hpp/Cargo.toml`、其锁文件和 `src-tauri/Cargo.lock`。随快照保留上游 `engine-rs/NOTICE.md`、MPL-2.0 及当前包含文件对应的告知。

**接口。** `TorrentInput::{Magnet(String), Metainfo(Vec<u8>)}`。宿主内部提供 `TorrentTransfers::open(input, route, cancel) -> Result<TorrentTransfer>`、`TorrentTransfer::files() -> Result<Vec<TorrentFile>>` 和 `TorrentTransfer::reader(file_index: u32, cancel: CancellationToken) -> Result<wt_core::Reader>`。`TorrentFile` 包含 `index`、`name`、`length`。片库身份从实际元数据和文件索引派生；混合种子的两个哈希由校验通过的同一份元数据关联。

- [x] 在 `torrent_playback.rs` 写 `reads_v1_v2_and_hybrid_swarms`。用同一合成 MP4 构建 v1、纯 v2、混合三份元数据，本机单独起种。分别用磁力与种子字节加入，先读头部，再读一个尚未下载的尾部范围。`assert_eq!(read, original[start..end])`。纯 v2 磁力只包含 `btmh`。测试 `torrent_metadata_cancel_releases_transport` 在只拿到磁力还未拿到元数据时取消，检查没有遗留任务。
- [x] 跑 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test torrent_playback`。预期宿主引擎接口或纯 v2 传输断言失败。
- [x] 从已校验的标签树引入 `wt-core` 及其 Rust workspace 依赖。由 `wt_core::Client::new` 按需启动客户端、`Client::add_torrent_spec` 加入、`File::new_reader` 读取。在调用结束、无消费者或取消时关闭相应读取或任务。检查上游 [ClientConfig](https://github.com/karmugilen/torrent-player/blob/v2.7.2/engine-rs/crates/wt-core/src/lib.rs) 与 [流传输](https://github.com/karmugilen/torrent-player/blob/v2.7.2/engine-rs/crates/wt-engine/src/stream_http.rs) 的取消和分片调度机制。
- [x] 对 HTTP(S) 种子、tracker 和 HTTP 辅助来源使用宿主获取和地址策略。根据选定路线建立 BT 传输；严格模式拦截未授权的私网、回环和保留地址，测试种子节点由隔离夹具许可。用 `ClientConfig::tracker_dialer` 接协议允许的 tracker 出站，在发现与连接边界校验实际目标。对引擎无法遵守的强制代理路线返回 `UNSUPPORTED`。用 `torrent_route_rejection_has_no_direct_dial` 断言此时观测到的直连数为零。
- [ ] 重跑该 Rust 测试，运行 `cargo +1.91 check --manifest-path src-tauri/Cargo.toml --locked`，再按 [Android 基线](2026-12-06-android-tv-test-plan.md) 构建 API 24 对应三种 ABI。记录 Windows、Android 及其他目标的编译边界。API 24 或 ABI 依赖失配时在本任务解决兼容差异。
- [ ] 提交 `feat(playback): integrate Torrent Player Rust engine`。

Windows 主程序已通过 Rust 1.91.1 检查。Android API 24 的 aarch64、armv7 和 x86_64 已通过 HPP crate 编译检查。Android 应用打包及设备验收仍待完成。

## Task 2 · 用媒体会话提供可拖动的 BT 文件

**文件。** 更新 `src-tauri/crates/hpp/src/media.rs`、`src-tauri/crates/hpp/src/media/torrent.rs`、`src-tauri/crates/hpp/tests/torrent_playback.rs`。从既有媒体路径复用请求方法、范围和会话失效约定。

**接口。** `register_torrent_file(transfer: TorrentTransfer, file_index: u32) -> Result<PreparedMedia>` 注册提供方、所选文件和可取消能力。本地会话向播放器提供普通视频的数据响应。每个读取者独立取消，`TorrentTransfer` 的最后一个活跃消费者决定播放临时任务何时关闭。

- [x] 写 `torrent_file_serves_head_and_byte_ranges`、`seek_cancels_only_the_old_reader`。验证 HEAD 可在只有元数据时返回总大小；请求文件最后一个字节得到 206，超出文件得到 416。当首个读取卡在未下载分片时，取消它并请求尾部，同时保留另一个正常读取者。
- [x] 跑 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test torrent_playback`，确认新增用例因尚无会话传输失败。
- [x] 将所选媒体字节放在 FreeTV 的回环会话中，用可取消的阻塞任务封装 `Reader`。只有已校验的字节进入响应。释放、拖动与已保存任务共享时按消费者引用关闭读请求。HEAD 不打开正文读取者。
- [x] 重跑 `torrent_playback` 和 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test transport`。完整文件读取、范围读取、取消和旧 HTTP 代理均须通过。
- [x] 提交 `feat(playback): stream verified torrent files through media sessions`。

## Task 3 · 接通 HPP、Miru 与点播选流

**文件。** 更新 `src/plugins/protocol.ts`、`src/plugins/client.ts`、`src/plugins/PluginMediaDetail.tsx`、`src-tauri/crates/hpp/src/model.rs`、`src-tauri/crates/hpp/src/media.rs`、`src-tauri/crates/hpp/src/ipc.rs`、`src-tauri/crates/hpp/src/capabilities.rs`、`src-tauri/crates/hpp/src/miru_content.js`。扩展 `src-tauri/crates/hpp/tests/playback_selection.rs`、`src-tauri/crates/hpp/tests/miru.rs` 与 `scripts/test-plugins.mjs`。按仓库约定同步 HPP 04、05、06、07、08、09 章、开发指南与状态表。

**接口。** `TorrentStream = { kind: "torrent"; url: string; fileIndex?: number; label?: string; serverId?: string }`；能力名 `playback.torrent`。宿主 IPC 的 `media.prepare` 增加可选 `allowTorrent`，仅用户主动播放或选中 BT 的入口传 `true`。需要选择文件时返回 `INTERACTION_REQUIRED`，在宿主生成的 `playbackChoices.torrentFiles` 携带 `{ requestId, files }`。经 `media.torrent.select({ requestId, fileIndex }) -> PreparedMedia` 完成，取消沿用请求取消命令。成功时返回既有 `PreparedMedia`。

- [x] 写 `background_does_not_start_torrent`、`cancelled_torrent_choice_cannot_open`、`torrent_is_available_after_http_alternatives` 和 Miru 的 `maps_magnet_to_torrent_stream`。在普通媒体和磁力混合夹具中验证默认普通流；只含磁力的 `preload`、来源抽查和首页预览维持零 BT 任务；显式选中的磁力获得文件选项；取消后提交原 ID 得到 `CANCELLED` 或失效结果。
- [x] 跑 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test playback_selection` 和同命令的 `--test miru`。新增断言因未声明 BT 类型及缺少选择入口失败。
- [x] 同步校验器和公开类型。旧宿主可由插件按能力降级到原有流。普通流保持排序与选流索引；BT 选项携带独立展示条目。显式点播的 BT 只有一个可播文件时直接打开，多文件沿用宿主选流界面并允许取消。
- [x] 增加 `scripts/test-plugins.mjs --torrent-playback` 的合成普通流、BT 流及 Miru 流脚本，浏览器只通过正常入口触发宿主，使用任务 1 的本地种子附件。验证 HPP、Miru、选文件、取消，实际进入播放器后再写进度。
- [x] 重跑两个 Rust 专项、`pnpm test:plugins --torrent-playback`、`pnpm build`、`pnpm docs:build`、`pnpm docs:test`。
- [x] 提交 `feat(hpp): expose selectable in-app torrent streams`。

## Task 4 · 手动打开链接和原生文件

**文件。** 新建 `src/plugins/OpenMedia.tsx`、`src-tauri/crates/hpp/src/media/open_input.rs`，更新 `src/App.tsx`、`src-tauri/src/plugins.rs`、`src-tauri/src/lib.rs`、`src-tauri/crates/hpp/src/ipc.rs` 和现有 Android 文档选择桥。扩展 `src-tauri/crates/hpp/tests/transport.rs` 与 `scripts/test-frontend.mjs`。

**接口。** WebView 调用 `media.open_input({ url, requestId }) -> PreparedMedia` 打开磁力、MP4 或 HLS；MPD 路径由 [兼容性任务 3](2026-12-07-playback-compatibility.md) 提供。Tauri 应用命令 `media_open_file(requestId) -> PreparedMedia | null` 中的 `null` 表示取消文件选择。两条入口复用任务 3 的 `playbackChoices.torrentFiles` 交互。原生文件选择返回授权句柄，宿主按区间访问所选媒体或读取有界种子元数据。

- [x] 写 `chosen_local_file_has_real_ranges`、`manual_magnet_opens_in_player` 和 `bad_media_address_preserves_input`。覆盖取消文件选择、取消种子文件列表、同一媒体的稳定本地身份和过大的种子元数据。
- [x] 跑 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test transport` 和 `pnpm test:frontend`，确认新增入口断言失败。
- [x] 接入「打开媒体」与已有播放器。HTTP(S) 先按主机规则解析，再通过宿主媒体会话明确判定文件或清单。原生移动文档 URI 由授权描述符读取。不能随机读取时流式复制到该次受限本地会话并提供取消。种子文件复用任务 1–3。
- [x] 重跑 Rust 和浏览器专项与 `pnpm build`。用一个 H.264/AAC 样本在 Windows 实际打开三类磁力和三个种子文件，拖到未预取区间；在 Android 手机和 TV 验证同样操作、原生文件选择、遥控焦点。记录 macOS、Linux、iOS 的实测结果或待验收项。
- [x] 提交 `feat(playback): open links video files and torrents in FreeTV`。

Chromium 联调验证地址错误后保留输入及普通视频、HLS 起播。Rust 验证纯 v2 磁力经手动入口读取尾段，以及本地文件 HEAD、Range 和释放。系统选择器需按设备验收。
