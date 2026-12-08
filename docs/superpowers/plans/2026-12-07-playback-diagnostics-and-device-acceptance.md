# 播放诊断与设备验收实施计划

> 执行时用 executing-plans skill。诊断阶段保留真实结果，设备回执记录实际行为。

**目标**

说明播放失败的发生阶段、允许导出诊断、区分播放缓存和离线文件，并验收现有电视接力与多格式聚合导入。

**架构**

复用来源检测和媒体探针，以同批请求标识串联插件、解析器、媒体代理和播放器结果。原生保存对话框导出已清理的记录。缓存清理与离线队列各操作自己的资源。

**技术栈**

Rust HPP、Tauri、React、现有 Rust 真实宿主与浏览器专项、T3 Code Device 面板。

**需求基准**

[现有交付与诊断要求](../specs/2026-12-07-free-tv-media-expansion-design.md) · [总计划](2026-12-07-free-tv-media-expansion.md)

## 全局约束

- 设备验收记录平台、版本、样本、起播、拖动、释放或恢复证据。编译、浏览器联调和设备验收分别记录。
- 诊断从当前用户操作获取最小必要结果。后台抽查沿用既有费用、取消与网络约束。
- 协议、宿主校验、公开类型、示例、开发指南和公开支持状态随受影响任务一起交付。涉及公开资料时运行 `pnpm docs:build` 和 `pnpm docs:test`。

## 重点核对

| 场景 | 断言 | 测试所属任务 |
| --- | --- | --- |
| 插件返回正常数据但代理取流失败 | 标为媒体读取失败并保留前两阶段成功结果 | 1 · `diagnosis_reports_first_failing_stage` |
| 日志和播放地址中带登录令牌 | 导出只含经清理的诊断，按选定位置保存 | 2 · `export_redacts_secrets_and_signed_urls` |
| 清理时播放正在缓冲且还有离线条目 | 下载文件仍可断网播放，同一活跃会话可继续 | 2 · `clear_cache_preserves_download_and_active_session` |
| 电视正在看节目，手机请求接力 | 实体或模拟遥控在本机确认，收到起播后手机才暂停 | 3 · `--playback-handoff-tv` 和双端设备场景 |
| 聚合清单只有一组加载失败 | 原生设备可安装其他组并保存订阅 | 3 · `--collection-import` 和移动/TV 场景 |

## Task 1 · 完整播放链路自检

**文件。** 更新 `src-tauri/crates/hpp/src/source_health.rs`、`src-tauri/crates/hpp/src/media/probe.rs`、`src-tauri/crates/hpp/src/ipc.rs`、`src/plugins/PluginDistribution.tsx`、`src/plugins/PluginPlayer.tsx` 和来源检测界面。扩展 `src-tauri/crates/hpp/tests/source_health.rs` 及 `scripts/test-plugins.mjs --source-management`。

**接口。** `PlaybackDiagnosis { requestId, steps: DiagnosisStep[] }`；每步由 `stage`、`status`、`message` 表示。阶段为插件、解析、媒体读取、播放器。宿主路由沿用 `source.check` 附带每阶段状态；播放器阶段只有拿到实际播放事件或失败时才记相应结果。

- [x] 写 `diagnosis_reports_first_failing_stage`。模拟插件错误、解析器错误、媒体响应 403 和播放器解码失败。断言前序成功步骤、失败阶段及未执行阶段，取消后不写成功结果。
- [x] 在 Rust 专项复现报告缺失。
- [x] 从现有来源检查、解析和探针记录结果，按媒体会话和请求 ID 关联实际播放器事件。BT 观察已建立会话的读取结果。
- [x] Rust `source_health` 和 `transport`、Chromium `--source-management`、前端类型检查通过。同步开发者测试指南和支持表。
- [x] 提交 `feat(diagnostics): report playback stages by request`。

## Task 2 · 诊断导出和占用清理

**文件。** 更新 `src-tauri/src/logging.rs`、`src-tauri/src/lib.rs`、`src-tauri/crates/hpp/src/ipc.rs`、`src-tauri/crates/hpp/src/media/disk.rs`、`src/plugins/CacheSettings.tsx` 与诊断界面。扩展 `src-tauri/crates/hpp/tests/disk_cache.rs` 及 `scripts/test-plugins.mjs --preferences`。

**接口。** `export_playback_diagnostics(requestId)` 经宿主保存对话框写本次文本。缓存统计在现有结果分别加可清理的媒体/字幕占用和下载占用。现有缓存清理按类别操作临时数据；`download.remove` 按下载 ID 删除保存的视频。

- [x] 加入 `export_redacts_secrets_and_signed_urls` 和 `clear_cache_preserves_download_and_active_session`。验证实际附件字段、清理中的媒体请求、已保存的离线文件及旧字幕占用迁移。
- [x] Rust 和 Chromium 均复现缺少分类占用。首次 Windows 日志专项在编译时耗尽可用内存，后续独立运行通过。
- [x] 生成脱敏附件，通过系统保存对话框写出。桌面路径用同目录临时文件原子替换，Android 文档 URI 由系统文档提供者提交，iOS 通过系统选择器导出完整文件。缓存统计来自实际存储。
- [x] Windows 日志专项 4 项、Rust 磁盘缓存 11 项、Chromium 设置和来源检测专项通过。更新公开状态与测试指南。
- [x] 提交 `feat(diagnostics): export reports and manage playback cache`。

## Task 3 · 电视续播、聚合导入与发布验收

**文件。** 复用 `scripts/test-playback-handoff.mjs`、`scripts/test-android-tv.mjs`、`scripts/test-plugin-collection.mjs`。按实测更新 `docs/developers/status.md` 与 `docs/plugin-protocol/IMPLEMENTATION.md`。

**接口。** 沿用 [电视续播设计](../specs/2026-12-06-phone-tv-playback-handoff-design.md) 的配对及起播回执和 [聚合导入设计](../specs/2026-12-07-plugin-source-collection-design.md) 的来源预览及订阅刷新。

- [x] Chromium 与 QuickJS 的 `--playback-handoff-tv`、`--playback-handoff-phone`、`--android-tv`、`--collection-import` 和 `--plugin-sync` 通过。电视端同时验证纯 BT 线路的本机选文件、取消，以及按手机时间实际起播后才回执。
- [ ] 用 [Android TV 测试计划](2026-12-06-android-tv-test-plan.md) 构建和安装相应 ABI。模拟器经 `device_list`、`device_open` 与绑定的 `agent-device` 启动、输入和查看；实体电视按同一场景用遥控器确认。检查目标集和时间、接力失败时手机状态、取消后电视原节目、聚合中部分来源失败和刷新新增。
- [ ] 对 Windows、Android 手机、Android TV 分别核对新播放路径。若手机和 TV 都声明 `playback.torrent`，增加同一已启用 BT 片源的接力样本，电视实际解码后才算成功。macOS、Linux、iOS 按设备可取得性完成起播、拖动、字幕、恢复及设备支持声明核对。用 [需求基准](../specs/2026-12-07-free-tv-media-expansion-design.md) 检查各阶段的测试证据，实机项目保留可复查的版本及操作记录。
- [x] 根据本地构建和浏览器专项更新公开支持状态，运行 `pnpm docs:build` 与 `pnpm docs:test`。当前交付保存在本地功能分支。
- [x] 提交对应验证记录与回归修复。

本批 Android x86_64 调试 APK 的版本为 0.1.0，最低 API 24。签名校验通过，清单包含电视启动入口和后台媒体服务。设备面板返回 `The device hub did not answer within 40 seconds.`，本轮没有可操作的 Android 设备。手机与电视的双端上机接力、真实锁屏和磁盘空间不足仍待验收。本机无 Xcode，iOS 原生运行及 macOS、Linux 窗口播放待对应环境验收。

本机独立审查后，下载续传按重定向后的地址、ETag 和范围确认连续性。Rust 逐字节验证同 ETag 的不同地址不会拼接。真实 Chromium 验证纯 BT 接力在电视选文件后按目标时间起播，以及 HLS 离线包保留所选配音和字幕。Rust 验证 DASH 分段返回 403 时的诊断、同一 BT 文件进度身份、重复 EPG ID 的频道重排，以及前台播放会话及时释放。

最终本地回归通过 HPP 196 项测试与 Windows 应用 7 项单元测试。Android API 24 的 HPP 构建检查覆盖 armv7、arm64 和 x86_64，应用整包签名检查覆盖 x86_64。前端构建、播放状态专项和开发文档检查通过。
