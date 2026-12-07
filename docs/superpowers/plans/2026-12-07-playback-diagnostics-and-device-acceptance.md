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

- [ ] 写 `diagnosis_reports_first_failing_stage`。依次模拟插件错、解析器错、媒体响应 403、播放器解码错。断言前序成功步骤仍可见且核心错误阶段对应实际失败；后续未发生的步骤显示未执行。取消后不写成功结果。
- [ ] 跑 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test source_health` 和 `pnpm test:plugins --source-management`，确认诊断阶段结果尚未上报。
- [ ] 从现有来源检查、解析与探针收集小范围结果，用当前媒体会话和请求 ID 关联实际播放器事件。对正在观看的 BT 使用已建立的 BT 会话信息，来源后台抽查继续遵循 [应用内 BT 计划](2026-12-07-in-app-bittorrent-and-open-media.md) 的触发边界。
- [ ] 重跑上述专项和 `pnpm build`，同步开发者测试指南和支持表。
- [ ] 提交 `feat(diagnostics): report playback stages by request`。

## Task 2 · 诊断导出和占用清理

**文件。** 更新 `src-tauri/src/logging.rs`、`src-tauri/src/lib.rs`、`src-tauri/crates/hpp/src/ipc.rs`、`src-tauri/crates/hpp/src/media/disk.rs`、`src/plugins/CacheSettings.tsx` 与诊断界面。扩展 `src-tauri/crates/hpp/tests/disk_cache.rs` 及 `scripts/test-plugins.mjs --preferences`。

**接口。** `export_playback_diagnostics(requestId)` 经宿主保存对话框写本次文本。缓存统计在现有结果分别加可清理的媒体/字幕占用和下载占用。现有缓存清理按类别操作临时数据；`download.remove` 按下载 ID 删除保存的视频。

- [ ] 写 `export_redacts_secrets_and_signed_urls`，报告含 `Cookie`、`Authorization` 和带查询令牌的地址，导出文件只保留请求、阶段、结果、平台等诊断字段。写 `clear_cache_preserves_download_and_active_session`，在一份完成的离线文件和一个活跃媒体请求同时存在时清缓存，断言离线文件仍能打开、活动会话继续。
- [ ] 跑 `cargo test --manifest-path src-tauri/Cargo.toml logging`、`cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test disk_cache` 与 `pnpm test:plugins --preferences`，确认导出及分类占用尚未满足期待。
- [ ] 在写出之前对敏感字段和地址转为有限诊断表示，按用户选择的位置原子保存。会话缓存与下载目录的分开统计来自实际存储。删除临时缓存时应用现有活跃资源保护。
- [ ] 重跑 Rust 和浏览器专项，核对一份实际导出文件及一次完成下载后的清理结果。更新公开状态与适用的说明。
- [ ] 提交 `feat(diagnostics): export reports and manage playback cache`。

## Task 3 · 电视续播、聚合导入与发布验收

**文件。** 复用 `scripts/test-playback-handoff.mjs`、`scripts/test-android-tv.mjs`、`scripts/test-plugin-collection.mjs`。按实测更新 `docs/developers/status.md` 与 `docs/plugin-protocol/IMPLEMENTATION.md`。

**接口。** 沿用 [电视续播设计](../specs/2026-12-06-phone-tv-playback-handoff-design.md) 的配对及起播回执和 [聚合导入设计](../specs/2026-12-07-plugin-source-collection-design.md) 的来源预览及订阅刷新。

- [ ] 跑 `pnpm test:plugins --playback-handoff-tv`、`pnpm test:plugins --playback-handoff-phone`、`pnpm test:plugins --android-tv`、`pnpm test:plugins --collection-import` 和 `pnpm test:plugins --plugin-sync`。确定手机装有同片源、电视空闲和已在看的两组样本。
- [ ] 用 [Android TV 测试计划](2026-12-06-android-tv-test-plan.md) 构建和安装相应 ABI。模拟器经 `device_list`、`device_open` 与绑定的 `agent-device` 启动、输入和查看；实体电视按同一场景用遥控器确认。检查目标集和时间、接力失败时手机状态、取消后电视原节目、聚合中部分来源失败和刷新新增。
- [ ] 对 Windows、Android 手机、Android TV 分别核对新播放路径。若手机和 TV 都声明 `playback.torrent`，增加同一已启用 BT 片源的接力样本，电视实际解码后才算成功。macOS、Linux、iOS 按设备可取得性完成起播、拖动、字幕、恢复及设备支持声明核对。用 [需求基准](../specs/2026-12-07-free-tv-media-expansion-design.md) 检查各阶段的测试证据，实机项目保留可复查的版本及操作记录。
- [ ] 用实际证据更新公开支持状态，运行 `pnpm docs:build` 与 `pnpm docs:test`。如果本批源码已获发布授权并推送，手动派发 Developer documentation 工作流，核对目标提交、线上页面和变化的下载内容。
- [ ] 提交对应验证记录与确有必要的回归修复。
