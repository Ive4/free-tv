# 手机在电视上继续看 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让 Android 手机点播播放器把当前分集和位置交给已配对的 Android TV，等电视实际起播后再暂停手机。

**Architecture:** 已认证的 App 遥控会话承载接力动作、取消和状态查询。电视先验证精确分集，按当前观看状态决定是否本地确认，再通过现有点播入口起播。遥控动作回执和播放器起播结果分别处理。

**Tech Stack:** Tauri 2、Rust、Axum、rustls、React、TypeScript、QuickJS 宿主、Playwright。

**Spec:** [手机在电视上继续看](../specs/2026-12-06-phone-tv-playback-handoff-design.md)，设计提交 `781451a`。

## Global Constraints

- 首版支持和验收同一局域网内的 Android 手机与 Android TV。
- 接力动作仅携带片源插件 ID、作品 ID、播放列表 ID、分集 ID 和有限非负的秒数。手机控制栏仅在有明确播放列表和分集时提供入口。
- 电视本地确认窗口为 30 秒。播放、缓冲、暂停中的节目与信息流播放占用电视。浏览页和首页自动预览为空闲。
- 接力发起的播放以手机明确提交的位置为起点，包括 `0`。电视按本机环境取流，HPP 使用既有的 `reason: "play"`。
- 突发断网沿用现有的 45 秒遥控会话空闲到期规则。两台设备各自按实际观看记录进度。
- 开始改动前按 [AGENTS.md](../../../AGENTS.md) §7.2 核对 [协议总览](../../plugin-protocol/README.md)、[实现说明](../../plugin-protocol/IMPLEMENTATION.md)、[公开支持状态](../../developers/status.md) 及相关完整章节。本功能沿用现有依赖与平台构建要求。

## Review Focus

- 遥控重连后复用请求号，旧连接的回执无法影响新接力。任务 1 的 `handoff_old_connection_cannot_finish_new_request` 覆盖。
- 读取详情期间电视开始播放另一节目，切换前应重新判断占用。任务 3 的 `testTvPlaybackHandoff` 覆盖。
- 电视等待确认时片源更新，旧详情和分页结果失效。任务 3 的 `testTvPlaybackHandoff` 覆盖。
- 播放事件先于初始定位完成，手机继续保持当前状态。任务 3 的定位事件测试覆盖。
- 手机在等待期间切到下一集，迟到成功回执无法暂停新分集。任务 4 的 `testPhonePlaybackHandoff` 覆盖。

---

## 文件职责

| 区域 | 路径及职责 |
| --- | --- |
| 电视原生遥控 | `src-tauri/src/tv_remote_handoff.rs` 定义接力请求与状态。`tv_remote.rs` 约束会话、序号和状态迁移。`tv_remote_http.rs` 接入加密状态查询及电视 IPC。`remote_core.rs` 和 `lib.rs` 注册模块和命令。 |
| 手机原生遥控 | `src-tauri/src/phone_remote.rs` 为同一会话的 App 动作统一取号，复用已配对设备连接和插件传输。 |
| 前端遥控 | `src/remote/playbackHandoff.ts` 定义消息类型。`phoneClient.ts` 提供共享手机 IPC。`TvRemote.tsx` 交付带请求身份的电视状态。`PlaybackHandoffReceiver.tsx` 负责分集校验、确认和取消。`PlaybackHandoffControl.tsx` 负责手机入口、设备选择和结果。 |
| 点播与播放器 | `src/App.tsx` 和 `src/store.tsx` 交付接力播放路由。`src/plugins/PluginMediaDetail.tsx` 和 `ContentPlayer.tsx` 登记电视观看状态。`src/components/Feed.tsx` 与 `PlayerControls.tsx` 接入手机按钮，`VideoSurface.tsx` 判定定位后实际起播。 |
| 验证 | 扩展现有 Rust 遥控测试和 `scripts/test-playback-state.mjs`。`scripts/test-playback-handoff.mjs` 从现有 `scripts/test-plugins.mjs` 进入，使用生产 App、QuickJS、合成分集与可拖动媒体，替代 Tauri IPC 的部分由 Rust TLS 测试互补。 |

运行任一浏览器专项前，先执行 `cargo build --manifest-path src-tauri/crates/hpp/Cargo.toml --example dev_host`。每个任务只暂存其 `Files` 列出的改动，检查暂存清单后提交。

### Task 1: 电视端认证、请求状态与取消

**Files:**

- Create: `src-tauri/src/tv_remote_handoff.rs`
- Modify: `src-tauri/src/remote_core.rs`, `src-tauri/src/tv_remote.rs`, `src-tauri/src/tv_remote_http.rs`, `src-tauri/src/lib.rs`
- Test: `src-tauri/src/tv_remote_tests.rs`, `src-tauri/src/tv_remote_http.rs` 的测试模块

**Interfaces:**

- Consumes: `RemoteSessions::submit`、`take`、`finish`、`check_transport` 及现有的 HTTP/TLS 分流。
- Produces: `Action::StartPlaybackHandoff { target: PlaybackHandoffTarget }` 和 `Action::CancelPlaybackHandoff { request_id: u32 }`。前者的 `target` 是 `{ pluginId, mediaId, playlistId, episodeId, positionSec }`，后者的动作字段为 `requestId`。一次接力的 `requestId` 是现有动作信封序号。
- Produces: `PlaybackHandoffReceipt { request_id: u32, phase: PlaybackHandoffPhase }`。JSON 为 `{ requestId, phase, reason? }`。阶段为 `resolving`、`confirming`、`starting`、`playing`、`cancelled`、`failed`。取消原因取 `declined`、`cancelled`、`timedOut`。失败原因取 `busy`、`sourceMissing`、`sourceUnavailable`、`episodeUnavailable`、`positionUnavailable`、`loginRequired`、`resolverRequired`、`playbackFailed`。
- Produces: `GET /v1/state?handoff=<requestId>` 在已认证 App 响应中返回 `handoff: PlaybackHandoffReceipt | null`。电视播放器就绪时，加密状态声明 `playbackHandoff: true`。本地 `tv_remote_poll` 接收可选 `handoffReady`，回传 `activeHandoff: { connectionId, requestId, phase } | null`，并在接力 `pending` 中带上 `requestId`。
- Produces: `tv_remote_handoff_update(connection_id: Uuid, request_id: u32, event: PlaybackHandoffEvent) -> Result<bool, String>`。事件为 `{ kind: "confirm" | "start" | "playing" }`、`{ kind: "cancel", reason }` 或 `{ kind: "fail", reason }`。返回值表示该请求接受了迁移。

- [ ] **Step 1. 添加失败测试。** 扩展现有独立会话及 TLS 夹具。以下断言分别落在指定测试中。

  ```rust
  // handoff_requires_paired_app_and_accepts_exact_position
  assert_eq!(submitted["action"]["target"]["positionSec"], 1450.0);
  assert_eq!(browser_submit.status(), StatusCode::FORBIDDEN);
  assert!(browser_state.get("playbackHandoff").is_none());
  assert!(browser_state.get("handoff").is_none());
  // handoff_replay_cancels_and_expires_without_dispatching_twice
  assert_eq!(receipt["requestId"], 1);
  assert_eq!(at_confirmation_deadline["phase"], "cancelled");
  assert_eq!(at_confirmation_deadline["reason"], "timedOut");
  assert_eq!(start_dispatches, 1);
  // handoff_old_connection_cannot_finish_new_request
  assert!(!old_connection_update);
  assert_eq!(replacement_connection_state["phase"], "resolving");
  ```

  在同一组权限测试中断言缺少播放列表、空标识、257 字节分集标识、负数或非数值位置及额外媒体 URL 均被拒绝，未入队的请求不产生状态。
- [ ] **Step 2. 跑红灯。** `cargo test --manifest-path src-tauri/Cargo.toml --lib handoff_` 与 `cargo test --manifest-path src-tauri/crates/remote-core/Cargo.toml --lib handoff_`。预期因尚无接力类型或操作而失败。Windows 默认工具链不兼容时使用项目文档的 `rustup run stable-x86_64-pc-windows-msvc cargo`。
- [ ] **Step 3. 实现状态。** 在 `tv_remote_handoff.rs` 定义上述强类型及迁移。插件标识遵循现有元信息规则，作品、播放列表和分集标识各为 1–256 字节。状态按 `resolving → confirming → starting → playing` 迁移，空闲电视直接进入 `starting`。`playing`、`cancelled`、`failed` 为终态。复用动作历史缓存每个接力回执，活跃请求在终态前保留，同会话同序号重试只读原状态。每个电视同时接收一个活跃接力。确认限时 30 秒，接力整体限时 120 秒，确认截止也受整体截止约束。未派发的动作按现有队列时限失效。取消直接在已认证动作入队处结束对应接力，电视下一轮查询即可撤下旧状态。
- [ ] **Step 4. 接通端点。** 复用 TLS 和会话校验，电视调用更新时同时核验 `connectionId`、`requestId`、阶段及截止时间。原有 `/v1/action` 回执继续表示动作执行或接受，起播结果从指定请求的状态读取。浏览器响应省略接力能力与明细，旧界面省略 `handoffReady` 时接力能力缺省。
- [ ] **Step 5. 跑绿灯。** `cargo test --manifest-path src-tauri/Cargo.toml --lib tv_remote` 和 `cargo test --manifest-path src-tauri/crates/remote-core/Cargo.toml --lib tv_remote_tests`。预期新增接力测试和原配对、遥控、插件传输回归全部通过。
- [ ] **Step 6. 提交本任务文件。** `git commit -m "feat(remote): track authenticated playback handoffs"`。

### Task 2: 手机原生连接与共用序号

**Files:**

- Modify: `src-tauri/src/phone_remote.rs`, `src/remote/PhoneRemote.tsx`
- Create: `src/remote/playbackHandoff.ts`, `src/remote/phoneClient.ts`
- Test: `src-tauri/src/phone_remote.rs` 的测试模块

**Interfaces:**

- Consumes: 任务 1 的动作与 `/v1/state` 约定，现有已配对列表、连接占用回执和插件传输。
- Produces: `playbackHandoff.ts` 的 `PlaybackHandoffTarget`、`PlaybackHandoffReceipt`、`PlaybackHandoffEvent`、`HandoffKey = { connectionId: string; requestId: number }` 和 `ActivePlaybackHandoff = HandoffKey & { phase: "resolving" | "confirming" | "starting" }`。字段、阶段和原因值与任务 1 一致。`HandoffKey.connectionId` 属于电视接收端，手机命令中的 `connectionId` 是手机本机的连接标识。
- Produces: `phoneCommand<T>(command: PhoneCommand): Promise<T>` 搬自现有手机遥控桥接。新增 `handoffOpen({ deviceId }) → { kind: "ready", connectionId, created, supported } | Occupied`，其中 `Occupied` 复用现有 `kind: "occupied"` 结果。`handoffStart({ connectionId, target }) → { requestId: number }`，`handoffState({ connectionId, requestId }) → PlaybackHandoffReceipt | null`，`handoffCancel({ connectionId, requestId }) → null`，`handoffClose({ connectionId }) → null`，`handoffTransferSource({ connectionId, pluginId }) → { message: string }`。

- [ ] **Step 1. 添加失败测试。** 在 `phone_handoff_shares_sequence_and_preserves_existing_connection` 中用现有 TLS 夹具捕获已认证请求。先发普通动作、接力动作和插件传输，再断开重连并发出旧连接的取消。

  ```rust
  assert_eq!(received_action_ids, [1, 2, 3]);
  assert_eq!(handoff_started["requestId"], 2);
  assert_eq!(reused["created"], false);
  assert_eq!(legacy["supported"], false);
  assert_eq!(after_stale_cancel_requests, before_stale_cancel_requests);
  ```

- [ ] **Step 2. 跑红灯。** `cargo test --manifest-path src-tauri/crates/remote-core/Cargo.toml --lib phone_handoff_`。预期缺少手机接力命令或序号测试失败。
- [ ] **Step 3. 实现原生连接。** 在 `Session` 生成本机不透明连接标识，用 `fn next_action_id(&mut self) -> Result<u32, ClientError>` 为普通 App 动作、App 插件传输和接力统一分配序号。保留旧桥接请求字段兼容。接力各操作验证当前连接标识，重连后拒绝旧操作。打开设备时复用已有会话或走现有配对连接，按加密状态能力判断版本。接力发送返回本机分配的请求号，从状态回执判断起播。传输失败时保持手机播放状态。取消和指定片源传输复用同一套原生连接与错误处理。
- [ ] **Step 4. 共享前端桥接。** 把 `PhoneRemote.tsx` 的 `PhoneCommand`、调用函数与设备清单所用的 `SavedTv`、`Devices`、`Occupied` 类型迁入 `phoneClient.ts`，加入上述接力接口。保留遥控页、鸿蒙适配和临时浏览器使用的现有消息形状。
- [ ] **Step 5. 跑绿灯。** `cargo test --manifest-path src-tauri/crates/remote-core/Cargo.toml --lib phone_remote`、`pnpm build` 和 `node scripts/test-plugins.mjs --phone-remote`。预期普通遥控与新命令均通过。
- [ ] **Step 6. 提交本任务文件。** `git commit -m "feat(remote): use the paired phone session for handoffs"`。

### Task 3: 电视确认、精确选集与起播

**Files:**

- Create: `src/remote/PlaybackHandoffReceiver.tsx`, `scripts/test-playback-handoff.mjs`
- Modify: `src/remote/TvRemote.tsx`, `src/remote/tvActions.ts`, `src/remote/playbackHandoff.ts`, `src/App.tsx`, `src/store.tsx`, `src/plugins/PluginMediaDetail.tsx`, `src/plugins/ContentPlayer.tsx`, `src/components/Feed.tsx`, `src/components/VideoSurface.tsx`, `scripts/test-plugins.mjs`
- Test: `scripts/test-playback-state.mjs`, `scripts/test-playback-handoff.mjs`。用现有夹具生成 MP4，并给本专项导入带后续分集页的来源。

**Interfaces:**

- Consumes: 任务 1 的本地轮询、更新和状态。任务 2 的 `HandoffKey`、`PlaybackHandoffTarget` 与事件类型。点播详情沿用 `media.getDetail` 和 `media.listEpisodes`。
- Produces: `HandoffStart = { kind: "handoff"; key: HandoffKey; target: PlaybackHandoffTarget; detail: MediaDetail; episode: Episode; pluginRevision: string }`，用于 `PageInput.kind === "media"` 的 `start?: SourceStart | HandoffStart`。
- Produces: `usePlaybackHandoffReceiver({ enabled, readViewing, open, close }): { active: (snapshot: ActivePlaybackHandoff | null) => void; accept: (key: HandoffKey, target: PlaybackHandoffTarget) => string; prompt: ReactNode }`。`open(start: HandoffStart): void` 推入目标页面，`close(key: HandoffKey): void` 仅弹出仍显示该接力的页面。
- Produces: `TvViewing = { id: string; suspend: () => Promise<void> }`、`registerTvViewing(view: TvViewing): () => void` 和 `readTvViewing(): TvViewing | null`。视频表面接收 `initialHandoff?: { positionSec: number; onResult: (result: "playing" | "positionUnavailable") => void }`。

- [ ] **Step 1. 添加失败测试。** 在 `scripts/test-playback-state.mjs` 扩展现有视频事件夹具。在 `testTvPlaybackHandoff` 使用生产 App，沿用 Android TV 脚本的 IPC 注入、键盘焦点定位和真实媒体等待。在 `scripts/test-plugins.mjs` 接入 `--playback-handoff-tv`。

  ```js
  assert.deepEqual(resultsAfterEarlyPlayingEvent, []);
  assert.deepEqual(resultsAfterSeekAndPlaying, ["playing"]);
  assert.deepEqual(resultsOutsideSeekableRange, ["positionUnavailable"]);
  assert.equal(beforeLocalConfirmation.mediaPrepareCalls, 0);
  assert.equal(await cancelButton.evaluate(el => el === document.activeElement), true);
  assert.equal(dispatched.episodeId, "paged-actual");
  assert.equal(dispatched.reason, "play");
  assert.equal(preparesAfterPluginRevisionChanged, 0);
  assert.equal(cancelledBeforeStart.route, originalRoute);
  assert.equal(targetProgressBeforePlaying, null);
  ```

  加入同序号错误分集、锁定分集、重复游标、详情未返回时电视切入占用、远程确认键、拒绝、过期和片源缺失场景。MP4 用 `2` 秒对比电视原有的 `4` 秒记录，再单独测 `0` 秒。无历史的目标起播前保持无进度，已有历史的目标保持上一次进度。失败时原节目进度仍可读。
- [ ] **Step 2. 跑红灯。** `node scripts/test-playback-state.mjs` 和 `node scripts/test-plugins.mjs --playback-handoff-tv`。预期定位确认、局域网动作或播放断言失败。
- [ ] **Step 3. 登记观看实例。** 在 `PluginMediaDetail.tsx` 登记电视主动打开的点播与信息流，在 `ContentPlayer.tsx` 登记前台直播和图文播放器。观看实例按节目和分集切换，缓冲、暂停及打开播放面板都沿用该实例。`suspend()` 暂停原节目，点播调用既有进度保存。回到原页面时由电视用户继续播放。
- [ ] **Step 4. 实现接收与确认。** 在 Android TV 的 `App.tsx` 启用接收器。`TvRemote.tsx` 将原生轮询中的接力动作、请求标识和活动状态交给它。接收器查找已启用、可见且具备点播能力的本机来源，用带请求 ID 的 `usePluginRequests().request("call", ...)` 读取详情与分页，供起播复用。遥控面板或其他本地确认界面占用时结束接力并回报 `failed/busy`。切换前重新核对观看实例、插件修订和请求有效期。占用时显示带 `data-tv-modal` 与 `data-tv-local` 的确认框，初始聚焦「取消」。本地通过后先执行 `suspend()`，再推入目标路由。取消、撤销或超时调用本请求的 `cancelAll()`，清理确认框和仍属本次接力的未起播页面。电视本地返回同样结束未完成的接力。轮询在本地确认和网络调用期间保持响应。
- [ ] **Step 5. 实现定位与起播报告。** 点播详情接受 `HandoffStart`，直接使用所附页面数据与明确的手机位置。原有 `SourceStart` 路径以对应目标的历史进度为先。`VideoSurface` 等待目标可定位，确认本媒体版本实际完成定位且开始播放后一次性报告。从该时刻记接力开始和观看进度。登录、解析器选择或最终播放失败走现有电视提示并报告原因，原节目可从保存的位置继续。准备完成、过期事件和旧版本事件无法产生成功。
- [ ] **Step 6. 跑绿灯。** `pnpm build`、`node scripts/test-playback-state.mjs`、`node scripts/test-plugins.mjs --playback-handoff-tv`、`node scripts/test-plugins.mjs --android-tv` 和 `node scripts/test-plugins.mjs --switch` 全部通过。
- [ ] **Step 7. 提交本任务文件。** `git commit -m "feat(player): resume the requested episode on Android TV"`。

### Task 4: 手机播放入口、双端验收与状态文档

**Files:**

- Create: `src/remote/PlaybackHandoffControl.tsx`
- Modify: `src/plugins/PluginMediaDetail.tsx`, `src/components/Feed.tsx`, `src/components/PlayerControls.tsx`, `scripts/test-playback-handoff.mjs`, `scripts/test-plugins.mjs`
- Modify: `docs/superpowers/specs/2026-12-02-tv-phone-remote-design.md`, `docs/plugin-protocol/08-frontend.md`, `docs/plugin-protocol/IMPLEMENTATION.md`, `docs/developers/status.md`
- Test: `scripts/test-playback-handoff.mjs` 的 `testPhonePlaybackHandoff` 和配对设备实测

**Interfaces:**

- Consumes: 任务 2 的手机命令，任务 3 的实际起播回执与任务 1 的失败原因。
- Produces: `usePlaybackHandoffControl(input: { playbackId: string; getTarget: () => PlaybackHandoffTarget; pause: () => void } | null): { trigger: ReactNode; overlay: ReactNode }`。`playbackId` 标识本次本地观看及分集，`getTarget()` 在发送时从视频元素读取实际位置。`FeedProps.handoffEpisode?: { playbackId: string; target: Omit<PlaybackHandoffTarget, "positionSec"> }` 由点播详情提供。普通和沉浸全屏控制栏共用 `PlaybackButtons` 的 `handoff?: ReactNode` 入口。

- [ ] **Step 1. 添加失败测试。** 用现有 Android UA 与生产播放器进入点播。只替代手机原生 IPC，在 `testPhonePlaybackHandoff` 按顺序交付接受、等待本地确认、真正起播、失败和迟到回执。在 `scripts/test-plugins.mjs` 接入 `--playback-handoff-phone`。

  ```js
  assert.deepEqual(submitted.target, {
    pluginId: "fixture.local", mediaId: "one", playlistId: "main",
    episodeId: "progressive", positionSec: 2,
  });
  assert.equal(pausedWhileTvIsConfirming, false);
  assert.equal(pausedAfterMatchingPlaying, true);
  assert.equal(pausedAfterLateReplyForPreviousEpisode, false);
  assert.equal(await fullscreenHandoffButton.isVisible(), true);
  assert.deepEqual(sentForMissingSource, ["fixture.local"]);
  assert.equal(closedReusedConnections, 0);
  ```

  在已暂停且定位到 `2` 秒的样本核对请求负载，用另一个正在播放的样本核对暂停时机。覆盖单设备、多设备、旧电视能力缺省、连接占用、掉线、切集/退出取消和从 `0` 发送。等候、失败或断线未确认期间保持手机原有播放状态。只在用户按下导入入口后传输缺失片源。
- [ ] **Step 2. 跑红灯。** `node scripts/test-plugins.mjs --playback-handoff-phone`。预期找不到接力按钮或相应动作。
- [ ] **Step 3. 实现手机控制。** Android 手机点播详情在已选定播放列表和分集时提供 `handoffEpisode`。`Feed` 持有同一份接力状态并向两种控制栏传入入口。打开设备列表或状态提示时，视频保持挂载。从已配对设备清单选目标，打开连接后先看 `supported`。开始时绑定本地观看标识和电视请求，其后查询该请求。用「等电视确认」「电视正在打开」「已在电视上播放」对应状态。只凭匹配的 `playing` 暂停原播放器。取消、切集、离开、后台切换停止该请求，若发送回执尚在途中，在取得请求号后取消。结束时仅关闭本次新建并仍匹配的连接。缺源按钮用已选电视的现有插件传输入口，按本地确认完成安装。
- [ ] **Step 4. 跑绿灯。** `pnpm build`、`node scripts/test-plugins.mjs --playback-handoff-phone`、`node scripts/test-plugins.mjs --playback-handoff-tv`、`node scripts/test-plugins.mjs --phone-remote` 和 `node scripts/test-plugins.mjs --android-tv` 全部通过。
- [ ] **Step 5. 验收两个设备。** 按 [Android TV 测试计划](2026-12-06-android-tv-test-plan.md) 选择 ABI，以 `pnpm tauri android build --debug --target x86_64 --apk --ci` 构建适用的模拟器包，ARM64 改用 `aarch64`。可用 `adb install -r` 安装。模拟器的打开、输入和截图通过 Device 面板的 `device_list`、`device_open` 和绑定的 `agent-device`。用两台已配对设备核对空闲接力、播放中用电视遥控确认与取消、缺源导入、起播失败与掉线。至少验证 MP4 定位和 HLS 定位，记录实际设备、构建及结果。区分实体电视、模拟器和构建验证。
- [ ] **Step 6. 同步说明。** 把实际交付的范围和设备证据写入本任务列出的遥控设计、宿主界面、实现说明及支持状态。执行 `pnpm docs:build` 和 `pnpm docs:test`，预期通过链接、锚点和下载包检查。清除本次验证生成的临时产物。
- [ ] **Step 7. 提交本任务文件。** `git commit -m "feat(player): send the current episode to Android TV"`。
