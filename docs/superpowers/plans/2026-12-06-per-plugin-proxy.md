# 按插件设置代理的实现计划

> 执行时使用 executing-plans。按复选框跟踪实现与验证。

**目标** 保存应用默认代理及默认开关，允许每个插件为自有接口和媒体选择跟随应用、直连或使用代理。

**结构** 在宿主选路，沿用插件索引和媒体资源提供者。一个请求快照同时决定网络连接和缓存标识。

**技术栈** Rust、reqwest、QuickJS、Tauri、React 和 Playwright。

**设计** [应用默认代理与单插件代理设置](../specs/2026-12-06-per-plugin-proxy-design.md)

## 约束

- 使用现有系统和自定义代理。代理地址与默认开关可独立保存，插件偏好随设备保存。
- 保持插件能力、资源提供者和平台网页登录契约，应用默认规则用于宿主分发请求。
- 保存前失败保留现有路由。新请求使用已保存的配置，已发出的请求沿用其快照。

## 任务 1 · 代理配置和接口

文件为 `proxy.rs`、`manager.rs`、`ipc.rs`、`network.rs` 以及 `tests/per_plugin_proxy.rs`，均位于 `src-tauri/crates/hpp/`。

- [x] 增加真实宿主测试，将旧 `off` 及有效地址迁为 `source: custom`、`enabled: false`。并行调用两个插件访问同一地址，分别断言来自代理和直连源站的响应。
- [x] 通过 `proxy.get`、`proxy.set({ source, enabled, url })` 和 `proxy.test({ source, enabled, url, target })` 使用应用偏好。`proxy.plugin.set({ id, mode })` 持久化 `default`、`direct` 或 `proxy` 并返回插件清单记录。
- [x] 让 `Network::proxy_route()` 返回有效 `Route`，在 HTTP 请求开始时捕获并贯穿连接池、缓存、在途去重和重定向。验证切换、重启、同 ID 覆盖、禁用插件配置、保存失败和代理故障。

## 任务 2 · 宿主媒体与检测

文件为 `media.rs`、`media/{disk,playlists,preload,probe}.rs`、`distribution.rs`、`content_snapshot.rs`、`source_health.rs` 及同一宿主测试。

- [x] 使用同一个 `Route` 快照构建媒体缓存标识并发送请求。让 HLS 子资源、MP4 Range、封面和字幕继续使用已登记的资源提供者。宿主下载网络取应用默认。
- [x] 路由配置变化后隔离页面快照、正在完成的检测结果和预取内容。核对同源不同路由以及片源和解析器配置相反时的真实请求结果。
- [x] 运行 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test per_plugin_proxy`，并运行相关的 `source_health`、`disk_cache`、`playback_performance` 和 `transport` 测试。

## 任务 3 · 界面、公开资料和验收

文件为 `src/plugins/{ProxySettings,HostContext}.tsx`、`src/plugins/{client,metadataCache}.ts`、`src/pages/Plugins.tsx`、现有前端测试和设计中列出的公开文档。

- [x] 在现有代理对话框中用来源选项和默认开关替代互斥的直连选项，用草稿测试并核对重新打开时显示的已保存设置。
- [x] 在插件设置加入三项选择和跟随应用的生效提示。仅在保存成功后刷新清单和相关前端缓存。浏览器测试覆盖关闭默认时保留自定义地址并给插件设代理。
- [x] 同步宿主网络、界面、媒体传输与验证说明。运行 `pnpm build`、`pnpm docs:build`、`pnpm docs:test`，并用真实开发宿主运行相关前端集成测试。

## 验收重点

- 旧配置关闭代理但已保存自定义地址，升级后仍可只给一项插件使用该地址。
- 同一 URL 的匿名缓存、HLS 分片与 MP4 起播字节依实际代理配置隔离。
- 解析器提供的流及子资源使用解析器偏好，来源提供的资源使用来源偏好。
- 写入失败时内存与磁盘仍使用此前的配置。代理连接失败时保留错误信号。
- 修改当前检测的代理后用新请求复测，手动标记的状态由用户处理。
