# 直播、外部地址与播放兼容实施计划

> 执行时用 executing-plans skill，以合成源验证每条播放路径。格式能力以真实设备播放结果为准。

**目标**

让用户导入 M3U 频道、确认打开外部协议，播放 DASH 并选择 ASS 字幕和独立音轨。

**架构**

M3U 交由宿主管理的直播来源，外部流沿既有确认入口。DASH、ASS 和独立音轨走所选媒体会话，在播放器中各自接入格式适配。

**技术栈**

Rust、Tauri、HPP、`quick-xml` 0.42、`dashjs` 5.3.0、SubtitlesOctopus `libass-wasm` 4.1.0。

**需求基准**

[直播、外部地址与播放兼容](../specs/2026-12-07-free-tv-media-expansion-design.md#直播外部地址与播放兼容) · [总计划](2026-12-07-free-tv-media-expansion.md)

## 全局约束

- 保持 FreeTV 的 Rust 1.91 基线、Android API 24 与已维护的 Android ABI 构建。各端按真实运行结果声明新增播放能力。
- HPP 插件继续在 QuickJS 内返回数据。宿主管理网络、选文件、任务生命周期与播放器。BT 出站遵循应用严格安全模式和已选择的网络路线。
- 协议、宿主校验、公开类型、示例、开发指南和公开支持状态随受影响任务一起交付。涉及公开资料时运行 `pnpm docs:build` 和 `pnpm docs:test`。

## 重点核对

| 场景 | 断言 | 测试所属任务 |
| --- | --- | --- |
| 同为 `#EXTM3U`，一个是 HLS、一个是频道列表 | 分别进入播放器和导入预览 | 1 · `m3u_identifies_channels_separately_from_hls` |
| RTSP 有可用普通播放流并发生连播 | 先播放普通流，只有外部确认按钮触发系统命令 | 2 · `external_launch_requires_confirmation` |
| MPD 刷新和跨域子资源 | 代理归属和新鲜度正确，旧会话不会请求新版本 | 3 · `dash_manifest_keeps_provider_and_version` |
| ASS 拖动时旧轨已经清除 | 上一条轨不会在新位置继续绘制 | 4 · `ass_seek_switch_disposes_renderer` |
| 外置音频缓冲时切倍速 | 以视频时间为准重新同步，暂停时二者皆停 | 5 · `external_audio_resyncs_after_seek_and_stall` |

## Task 1 · 导入与刷新 M3U 频道

**文件。** 新建 `src-tauri/crates/hpp/src/m3u.rs`，更新 `src-tauri/crates/hpp/src/distribution.rs`、`src-tauri/crates/hpp/src/lib.rs`、`src/plugins/PluginDistribution.tsx`、`src/plugins/client.ts`、`src/plugins/LivePage.tsx`。扩展 `src-tauri/crates/hpp/tests/distribution.rs` 和 `scripts/test-plugins.mjs`。

**接口。** `ImportKind::M3u` 映射到同一来源的 `live.getGroups/listChannels/resolve`。解析输出 `M3uChannel { id, group, name, url, logo }`。有唯一 `tvg-id` 时沿用；否则用分组与频道名作为稳定身份，发现重复身份时预览显示具体冲突。单条 HLS 识别与 [打开媒体任务 4](2026-12-07-in-app-bittorrent-and-open-media.md#task-4--手动打开链接和原生文件) 共享清单判定。

- [x] 写 `m3u_identifies_channels_separately_from_hls` 和 `m3u_refresh_preserves_channel_id`。输入 M3U 直播组含 `tvg-id="news"`，刷新时修改地址和显示名、交换顺序，`assert_eq!(before.id, after.id)`。HLS 样本含 `#EXT-X-STREAM-INF` 或 `#EXT-X-TARGETDURATION`，走播放入口。混入不可读地址的频道仍可分组看到其他结果。
- [x] 跑 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test distribution m3u`，预期识别和稳定身份测试失败。
- [x] 解析有界 UTF-8 频道清单，用最终清单地址解析相对 URL。沿用订阅存储、预览和同意导入流程。频道取流仍执行宿主协议与目标校验，沿用 HLS 和普通视频播放器。
- [x] 增加 `scripts/test-plugins.mjs --m3u-import` 专项，从导入到选组、切台、刷新和坏频道恢复走真实宿主。运行上述 Rust 专项、`pnpm test:plugins --m3u-import`、`pnpm test:plugins --collection-import` 和公开文档两项检查。文档同步 01、08 章及分发指南。
- [x] 提交 `feat(live): import and refresh M3U channel lists`。

Chromium 与真实宿主联调通过 MP4、HLS、分组切台、订阅保存与聚合导入。Rust 回归验证列表刷新和稳定频道身份。

## Task 2 · 确认后打开外部协议

**文件。** 更新 `src-tauri/crates/hpp/src/media.rs`、`src-tauri/src/commands.rs`、`src/plugins/ExternalPlayback.tsx`、`src/plugins/PluginMediaDetail.tsx`、`src/plugins/ContentPlayer.tsx`。扩展 `src-tauri/crates/hpp/tests/playback_selection.rs` 与 `scripts/test-frontend.mjs`。

**接口。** `choices.external` 继续使用 `{ url, app?, mime?, expiresAt? }`。RTSP、RTMP、eD2k 选中后返回可确认的交互结果；由用户点击调用现有 `open_external_media`。留在普通媒体会话的地址按现有选择处理。

- [x] 写 `external_launch_requires_confirmation`。让夹具返回 MP4 和 RTSP，断言自动播放 MP4，切到 RTSP 后点击取消，系统命令调用次数仍为零。确认后调用一次。系统无处理程序时保留复制地址和换线路入口。
- [x] 跑 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test playback_selection external` 和 `pnpm test:frontend`，确认用例因可确认选项缺失而失败。
- [x] 从已校验的源流或解析器流中保留可打开的外部候选。调用系统前再次校验允许的协议与过期边界。采用合成外部处理程序或 IPC 回执验证，交接参数只包含地址。同步 HPP 05、08 章及支持状态。
- [ ] 重跑两个专项和公开文档检查，验收确认、取消、连续点击、无处理程序和 Android TV 焦点。
- [ ] 提交 `feat(playback): confirm RTSP RTMP and eD2k handoffs`。

## Task 3 · 代理 MPEG-DASH 并接到播放器

**文件。** 新建 `src-tauri/crates/hpp/src/media/dash.rs` 和 `src/plugins/dashPlayback.ts`。更新 `src-tauri/crates/hpp/src/media.rs`、`src-tauri/crates/hpp/src/capabilities.rs`、`src/plugins/PluginPlayer.tsx`、`src/plugins/mediaCapabilities.ts`、`package.json` 及相关锁文件。扩展 `src-tauri/crates/hpp/tests/transport.rs` 和 `scripts/test-media-capabilities.mjs`。

**接口。** `rewrite_mpd(bytes, final_url, provider, version) -> Result<RewrittenMpd>` 产生只指向该会话的本地 MPD；模板注册时固定允许的 Representation 和参数形式。前端使用按需加载的 [dash.js 5.3.0](https://github.com/Dash-Industry-Forum/dash.js/releases/tag/v5.3.0) 播放 `format: "dash"`。注册能力时同时验证宿主代理可用和播放器的实际 MSE 能力。

- [x] 写 `dash_manifest_keeps_provider_and_version`。覆盖重定向后 BaseURL、`SegmentTemplate` 的编号及时间变量、`SegmentTimeline`、`SegmentList`、`SegmentBase` 初始化与媒体字节区间。在 fixture 的解析器代理上检查预期自定义头和 206，检查跨源凭据隔离和过期会话。动态 MPD 第二次请求返回更新清单，验证已有播放继续。
- [x] 跑 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test transport dash` 和 `node scripts/test-media-capabilities.mjs`，确认真实代理和能力断言失败。
- [x] 用现有锁文件系列的 `quick-xml` 有界解析 MPD，禁用外部实体、远程 XLink 和外部 DTD。逐层解析 BaseURL 后将初始化、索引、清单刷新及分段地址登记为本地资源。模板仅展开当前会话登记的参数并重新执行网络策略。按 HPP 第 09 章，对超出实现范围的清单返回 `UNSUPPORTED`。
- [x] 在播放器增加第三种附件路径并复用其停止、错误和刷新生命周期。HLS 继续由现有 HLS 路线承担。`media.open_input` 按 MPD 内容走同一解析器。
- [x] 跑 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test transport`、`node scripts/test-media-capabilities.mjs` 和 `pnpm build`，同步公开状态与能力说明。用带头的 MPD 样本做起播和拖动。
- [x] 提交 `feat(playback): proxy and play MPEG-DASH`。

## Task 4 · 渲染和切换 ASS 字幕

**文件。** 新建 `src/plugins/assSubtitles.ts`，更新 `src/plugins/PluginPlayer.tsx`、`src/components/PlayerControls.tsx`、`src-tauri/crates/hpp/src/media.rs`、`src-tauri/crates/hpp/src/media/subtitles.rs`、`package.json` 与锁文件，扩展 `src-tauri/crates/hpp/tests/transport.rs` 和 `scripts/test-watch-experience.mjs`。

**接口。** `attachAss(video: HTMLVideoElement, trackUrl: string): Promise<AssAttachment>`，`AssAttachment.dispose()` 中止并移除该轨的绘制。字幕请求使用已有会话 URL。播放器沿用选轨入口，选中的 VTT/SRT 与 ASS 各由适配器渲染。

- [x] 写 `ass_seek_switch_disposes_renderer`。夹具在第 1 秒和第 8 秒有位置、颜色不同的对白。验证 ASS 后跳到第 8 秒，切到 VTT 或关闭字幕，上一字幕层清除。另用带头字幕验证原始 ASS 由所属提供者代理。
- [x] 跑 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test transport subtitle` 和 `pnpm test:experience`。新增断言因 ASS 被过滤或缺少可清理的字幕层而失败。
- [x] 通过宿主校验和资源代理交付 ASS 原文。将 [SubtitlesOctopus](https://github.com/libass/JavascriptSubtitlesOctopus) worker、WASM、旧版兼容资源和字体随应用提供，记录源码及依赖告知。播放时按需加载，切换或释放会话时清理。对不满足 renderer 的环境按实际能力呈现可用字幕轨。
- [x] 重跑 Rust、浏览器专项、`pnpm build` 和公开文档检查。桌面 Chromium 验证了两条中文对白的颜色与拖动后切换。
- [ ] 至少一台 Android/TV 原生端实际呈现的位置、样式和时间。
- [x] 提交 `feat(subtitles): render and switch ASS tracks`。

## Task 5 · 选择独立音轨

**文件。** 更新 `src/plugins/protocol.ts`、`src-tauri/crates/hpp/src/model.rs`、`src-tauri/crates/hpp/src/media.rs`、`src/plugins/client.ts`、`src/plugins/PluginPlayer.tsx`、`src/components/PlayerControls.tsx`。新建 `src/plugins/externalAudio.ts`，扩展 `src-tauri/crates/hpp/tests/playback_selection.rs`、`scripts/test-playback-state.mjs` 与 `scripts/test-watch-experience.mjs`。

**接口。** `PlaybackInfo.audioTracks?: AudioTrack[]`；`AudioTrack = { id: string; url: string; format: "progressive" | "hls"; language?: string; label?: string; headers?: Record<string, string>; default?: boolean }`。宿主把轨道转换成按提供者归属的本地会话 URL。独立音轨适配器以当前视频时间和播放状态为准。

- [ ] 写 `external_audio_resyncs_after_seek_and_stall`。用同时间轴的视频和外置音频，播放后切轨并定位至第 8 秒。强制音频重新缓冲，验证恢复后两者继续同一位置；设置 1.5 倍速、暂停和关闭外置轨，验证两播放器的命令、资源释放和原视频音轨恢复。
- [ ] 跑 `node scripts/test-playback-state.mjs`、`pnpm test:experience`，确认新增断言失败。
- [ ] 让宿主校验和代理音频，合并解析结果时保持轨道所属提供者。选择外部轨时载入一个伴随音频元素，播放、跳播、倍速和暂停跟随视频，延迟或错误显示当前轨状态。处理完旧轨释放后再替换声音输出。协议 05、06、09 章及公开类型同步列出时间轴、请求头和默认轨道语义。
- [ ] 跑两个浏览器专项、`cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test playback_selection`、`pnpm build` 和公开文档检查，上机检查同步和轨道切换。
- [ ] 提交 `feat(playback): select synchronized external audio tracks`。
