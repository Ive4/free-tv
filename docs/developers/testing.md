# 调试与验收

在插件“设置与日志”读取日志，先确认初始化，再调用具体方法。记录请求标识、错误码和字段路径，避免复制凭据。播放失败和来源检测结果中可以查看逐阶段诊断。

| 症状 | 检查 |
| --- | --- |
| 安装后运行失败 | 工厂 I/O、必需方法、requires |
| 搜索为空 | 字段映射、条目校验、真实 ID |
| 第二页失败 | 游标、闭包状态、取消 |
| 图片或视频 403 | 资源请求头、Cookie 提供者、CDN 地址 |
| 刷新无效 | reason:refresh、过期缓存、毫秒有效期 |
| 页面流不能播 | 匹配解析器、页面是否误标为 MP4 |
| Android 列表失败 | 相对条目先用“选择列表所在目录”授权，检查文件名、子目录及是否越界；单文件授权不包含兄弟文件 |

## 播放能力测试

`hg.env.media` 是实际播放前端注册的加载快照。单独运行 Rust/stdio 宿主时默认 codecs/formats 均为空；使用 stdio 适配器的测试可先调用宿主动作 `host.media.configure`，参数例如 `{ "codecs": ["h264"], "formats": ["hls", "progressive"] }`。这是宿主测试接口，不是插件可调用的 hg API。内存假宿主通过 `createMockHost({ env: { media: ... } })` 显式注入测试能力，不能据此声称设备支持。

`node scripts/test-media-capabilities.mjs` 检查路径选择、API 返回值、编码交集、启动注册等待及失败重试；Rust `tests/media_capabilities.rs` 检查真实 QuickJS 快照、点播/直播/解析器参数、重复注册与能力变化。它们不进行视频样本解码或 UI 验收。

## 仓库验证

启动与片库偏好专项：先运行 `cargo build --manifest-path src-tauri/crates/hpp/Cargo.toml --example dev_host`，再运行 `node scripts/test-plugins.mjs --preferences`。检查启动页面持久化、非首页启动不请求首页媒体、关闭自动播放后的手动启动、空首页来源、分类列数与宽度上限，以及勾选删除历史。`cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test content_library` 检查删除整批校验、落盘恢复、跨来源隔离和收藏保留。若设置了 `CARGO_TARGET_DIR`，构建与浏览器测试应使用同一值。

目录导入专项：`cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test distribution --test automatic_updates` 覆盖不透明 URI 适配、只读取勾选条目、身份不符、错误隔离、预览取消及更新回归。运行 `node scripts/sync-android-network.mjs` 后，在 `src-tauri/gen/android` 执行 `./gradlew.bat :app:testX86_64DebugUnitTest -x :app:rustBuildX86_64Debug` 验证 Android 中文/编码/子目录路径及越界拒绝。设备另验系统授权、取消选择、不同文件提供者、重启后重新授权和保留数据安装。

Miru 专项运行 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test miru`。本地脚本和索引夹具通过真实 QuickJS 验证导入、身份校验、订阅更新、分页、分集和播放数据。构建 `dev_host` 后运行 `node scripts/test-plugins.mjs --import-auto`，在浏览器验证索引导入、搜索、MP4 起播和切换 HLS 分集。用外部仓库验收时，分别记录可导入、初始化、列表和搜索、详情、取流与媒体字节抽查结果。

聚合导入专项运行 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test distribution collection` 与 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test plugin_sync collection`，覆盖子来源身份与重定向、失败隔离、选装与限制、取消、重复 ID、订阅和 WebDAV 保留。运行 `pnpm test:plugins --collection-import`，用本地 HTTP 夹具在 Chromium 及真实 Rust 宿主中验证具名分组、同 ID 互斥选择、保存一个聚合订阅和刷新后的默认选项。已有 `dev_host` 时也可运行 `node scripts/test-plugins.mjs --collection-import`。可通过 `BROWSER_EXECUTABLE` 指定 Chromium 浏览器路径。原生客户端上的导入入口和焦点操作需另做设备验收。

片库同步专项运行 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test library_sync`。本地 WebDAV 夹具覆盖同时写、零秒重新播放、编辑进行中的同步、远端缺少文件版本、历史删除和收藏追更的并发合并。浏览器专项 `pnpm test:plugins --library-sync` 使用两个真实 Rust 宿主，覆盖离线收藏修改、重连及同步后片库。

日志/卸载专项：`cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --lib native::logs` 检查 240 行/分钟、2000 行保留、单行含 details 的 2 KiB 限制与丢弃计数；`cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test log_limits` 检查插件日志、校验告警和业务错误共用限额。`cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --lib runtime::lifecycle_tests` 检查正常卸载通知、禁止 I/O、抛错/死循环/挂起 Promise 的停用耗时，以及中断运行时跳过通知。

初始化专项：`cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test runtime_initialization` 检查挂起 Promise 和持续微任务均受 5 秒总预算限制、多个短同步片段可累计超过 1 秒、同步死循环被中断，以及工厂不可调用 HTTP/存储/Cookie/HTML/定时器。`cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --lib runtime::initialization_tests` 检查取消初始化后线程释放资源。

模块顶层专项：`cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test module_initialization` 检查顶层 await 挂起、持续微任务、同步死循环和多个短片段的时间边界，并检查预览及仅安装不运行工厂。模块求值与元信息检查共用 5 秒；启用时工厂另有 5 秒预算。

网络调度专项：`cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --lib network::scheduling_tests` 使用真实 HTTP 慢响应检查匿名 GET 合并、实际 query/有效头、独立取消和超时、认证请求隔离、每主机 4/每插件 6 的响应体并发限制，以及媒体独立队列与共享冷却。`cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test media_scheduling --test playback_performance` 检查前台播放打断预取、排队/传输期间跳过新预取、结束后恢复预取，以及 MP4/HLS 缓存复用。

共享刷新专项：`cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test transport shared_refresh` 检查同版本并发只解析一次、单个与全部等待者取消、释放会话、失败保留旧映射及重试、旧 HLS 子资源失效和新版本寻址。`node scripts/test-playback-state.mjs` 检查同一会话换版本会重载视频并恢复当前秒数，旧播放请求不能覆盖新状态；`node scripts/test-next-episode.mjs` 检查连播准备的复用与取消。均不替代设备上的播放连续性验收。

外部流专项包含在 `tests/playback_selection.rs`：正常播放、预加载、刷新及解析器返回的外部流被过滤，全部为外部流时返回 `UNSUPPORTED` 且不创建活跃媒体会话；混合流保留可播放候选。协议仍校验外部地址与提示字段，外部打开能力待后续实现及设备验收。

字幕专项：`cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --lib media::subtitles` 检查 SRT 时间轴、UTF-8、UTF-16 BOM、GBK charset 与非法输入；`cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test transport srt_tracks` 检查真实 QuickJS 到媒体代理的格式声明、轨道元信息、转换后的 Range/HEAD、坏轨不影响视频及会话释放。设备上另需验证默认字幕、多轨切换、关闭字幕与视频继续播放；专项测试不代表设备验收。

```powershell
pnpm install --frozen-lockfile
pnpm build
$env:CARGO_INCREMENTAL = '0'
cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --locked --lib --tests -j 2
cargo build --manifest-path src-tauri/crates/hpp/Cargo.toml --locked --example dev_host -j 2
node scripts/test-plugins.mjs
pnpm docs:build
pnpm docs:test
```

浏览器套件使用真实 Rust/QuickJS 和生产 React，仅用 stdio 代替 Tauri IPC；媒体由本地合成。它不等于原生窗口或实际站点验收。测试期间不要重建 Windows dev_host.exe。

播放体验可单独运行 `pnpm test:experience`（或在已有 dev_host 构建上运行 `node scripts/test-plugins.mjs --experience`）。覆盖首页轻量预览、详情确认、选集分页、预览会话接续、桌面全窗口播放、移动端控制和退出恢复；分类、搜索、收藏及历史入口应先显示详情，不自动播放。截图输出到 `output/playwright/watch-experience/`。原有搜索、设置和移动手势回归运行 `pnpm test:frontend`。

发布前检查：单文件与列表选装、重复导入、版本一致；搜索/首页→详情→真实分集→实际解码；第二页、切线、拖动、刷新、取消；重载与持久化。每个声称支持的平台都应验证本地会话到播放器的完整链路。

假宿主用于字段映射，不能证明隔离、配额、Cookie、媒体代理或原生解码。报告分别记录模拟、真实宿主、上游和设备验证。

## 网页登录

`createMockHost({ webview })` 可注入返回 `{ finalUrl }` 的登录夹具。假宿主会根据该注入设置 `webview` 特性，适合测试登录方式的显隐和站点账号响应。

`cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test web_login` 用真实 QuickJS、认证表单 IPC 和模拟登录窗口验证用户动作、超时、取消及预算恢复。`cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --lib network::web_login_tests` 检查会话隔离、同源请求、登出和换号。

在支持网页登录的客户端，可按以下步骤验收真实站点。

1. 在插件页打开“设置与日志”，在“插件账号”选择网页登录，确认窗口顶部显示预期站点。
2. 在站点完成登录。窗口可在满足 `doneWhen` 后自动返回。若 Windows 窗口仍开着，点顶部的“关闭”或标题栏的 ×，宿主会在关窗前核对完成条件。
3. 回到“插件账号”核对昵称，收起并重新打开“设置与日志”，确认 `auth.getProfile` 仍能从同源接口取回同一账号。
4. 点“退出登录”，确认账号区重新显示登录方式。再发起一次登录，这次在填写账号前点“关闭”，确认此次操作以 `CANCELLED` 结束。

Windows 与 Android 的实际验收环境见[实现范围](../plugin-protocol/IMPLEMENTATION.md)。

## 代理与 Android release

「设置 → 网络 → 代理访问」保存代理来源和默认选路。自定义地址支持 HTTP、HTTPS、SOCKS。内置代理接受最高 8 MiB 的 Clash/Mihomo YAML（含缓存并限制在应用私有目录内的 `proxy-providers`/`rule-providers`）、逐行节点链接以及 Base64 编码的节点列表，最多可保存 32 个命名配置并在设置弹窗或播放器内代理面板切换（各配置缓存目录相互隔离，删除后清理）。可导入文件或添加返回这些内容的 HTTPS 订阅。验证订阅摘要优先显示下载文件名，缺少文件名时显示主机名。点「修改订阅」后，可直接查看和编辑原地址。手动更新后，仍可用的固定节点应保留。确认删除全部配置并保存后，重开设置检查配置已移除，代理来源为跟随系统。到插件详情可选择「跟随应用」「直连」「使用代理」或「自动」。插件接口、封面、字幕和视频按归属选路，独立解析器有自己的设置。网页登录使用平台网络栈。

内置代理自动化回归可直接运行 `pnpm test:proxy`，一次执行静态检查（许可证、清单与遗留引用）、文档构建与测试、3 组 `cargo check`、默认线程栈下的 concord Rust 代理测试（清除 `RUST_MIN_STACK`）以及基于真实 Chromium 与 `dev_host --features builtin-proxy` 的端到端代理选路与节点切换验证。可按需使用 `pnpm test:proxy:e2e`（仅浏览器 E2E）、`node scripts/test-proxy.mjs --static-only`、`--rust-only`、`--skip-docs` 或 `--skip-browser`。

全量 E2E 统一入口为 `pnpm test:e2e`（`node scripts/test-e2e.mjs`），顺序执行全部 Node 单元/契约测试（7 组）以及基于 Chromium 与真实 Rust/QuickJS `dev_host --features builtin-proxy` 的全部浏览器 E2E 套件（27 组，含新增的 `--media-acceleration` 多连接加速/HLS ByteRange/DASH/多节点切换与 `--plugin-updates` 共享清单去重/后台更新通知/播放中延迟更新）。支持 `--list`、`--only <a,b>`、`--skip <a,b>`、`--unit-only`、`--browser-only`、`--skip-build`、`--fail-fast`、`--concurrency <N>` 和 `--json <path>`。

宿主回归运行 `cargo test --locked --manifest-path src-tauri/crates/hpp/Cargo.toml --features builtin-proxy --test per_plugin_proxy --test builtin_proxy --test builtin_proxy_import --test builtin_proxy_geo --test proxy_failover`。`pnpm test:proxy` 会显式清除 `RUST_MIN_STACK`，以默认系统线程栈检查组合宿主调用不会发生栈溢出；手动调试单项测试时才按需临时设置 `RUST_MIN_STACK`。这些用例覆盖自定义代理、真实 concord 出站、Base64/明文节点列表容错去重导入、`proxy-providers`/`rule-providers`（含私有目录越界拒绝）与 HTTP 重定向故障路径。导入用例会保存固定节点并重新加载设置，再确认连接到达所选节点。GEO 用例检查缺少 GeoSite/GeoIP/ASN 库时的导入错误，以及从磁盘加载库后按域名匹配选路。故障用例会停掉主用节点，再检查备用节点接管、旧播放地址需要刷新以及刷新后读取恢复。`builtin_proxy` 与 `streaming_playback`（启用 `builtin-proxy` 特性）还覆盖内置代理固定出口连接池复用及断连故障转移、`multiNodeMedia` 默认关闭/持久化/省略保留，以及多节点并发分片轮转、403/出口绑定自动回退单节点与 HLS 规范缓存键复用。

Linux 和 Apple 平台构建内置代理需要 CMake 3.22 或更新版本、C/C++ 工具链和 libclang。HarmonyOS 使用 `DEVECO_SDK_HOME` 指向的 SDK，先运行 `pnpm harmony:prepare`，再用 Hvigor 组装 ARM64 HAP。GEOIP、GEOSITE 和 IP-ASN 数据库不再随 HarmonyOS 安装包预置，而是在导入引用相关规则的配置时由内核从默认来源或配置 `geox-url` 镜像按需下载并缓存到应用私有目录。

保存后新请求使用新规则。播放可以继续使用已经缓冲的内容。会话检测到已知出口变化时会刷新播放地址。连接测试按草稿的选路规则发送请求，测试所用的内置代理实例与正式流量隔离。自动模式的测试结果显示本次使用的出口。内置代理还支持在代理组内点击「测试节点」或「测试此组」，经 `proxy.nodes.test` / `proxy.nodes.progress` 并发探测全部或指定节点延迟与可用性（默认使用代理组配置地址或 `https://cp.cloudflare.com/generate_204`，显式目标受严格安全策略校验）；该测速为只读探测，不会改写 `select` 组运行态健康状态，结果支持仅看可用、按延迟排序和随时停止。分类页代理设置弹窗同样提供当前片源代理模式切换、节点测速与节点选择。VPN 和 TUN 由操作系统接管。

系统模式使用 `HGHUB_PROXY` 覆盖值或平台固定代理、代理环境变量；Android 读取系统 HTTP 代理属性，Linux 另支持 GNOME 手动代理。PAC 自动配置脚本不在当前支持范围。代理选择仍保留目标地址与重定向检查。

真实路由回归运行 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test per_plugin_proxy`。本地源站与测试代理用不同响应验证接口、媒体和解析器归属，切换后复测及保存失败也由该测试覆盖。代理设置界面回归使用 `pnpm test:experience`。

Android 的封面和媒体通过应用内 HTTP 回环服务提供。`scripts/sync-android-network.mjs` 在构建前将受版本管理的网络配置同步到生成工程，只允许 `127.0.0.1` 和 `localhost` 明文连接。重新执行 Android init 后也需同步；验收 release 时检查 APK 内的 manifest 与 XML，不能仅凭 debug 可播放判断 release 正常。

同一同步脚本也会复制 Android 的 `OrientationPlugin.kt`。播放器通过已注册的 `set_orientation` 命令切换 Activity 的系统方向，退出时恢复进入前的方向设置；横屏不再依赖 CSS 旋转。浏览器只能模拟视口尺寸变化，系统方向与状态栏行为需在 Android 上确认。

应用主 Cargo 清单的开发配置禁用增量编译，以避免当前 E: 文件系统不支持硬链接时出现旧增量对象的未解析符号。若已有损坏产物，可先执行 `cargo clean --manifest-path src-tauri/Cargo.toml -p hghub-hpp`，再运行 `pnpm app:dev`。

## 播放诊断专项

运行 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test source_health` 和 `pnpm test:plugins --source-management`。检查插件和解析器错误、HTTP 403、已读取但解码失败的媒体。来源抽样的播放器阶段显示未执行。实际播放按媒体会话版本接受起播和失败事件，释放后的事件返回取消。

导出诊断时可选择保存 JSON 文件。附件字段限于请求标识、平台、版本、阶段、结果和可用的 HTTP 状态码。用 `cargo test --manifest-path src-tauri/Cargo.toml --lib logging` 核对实际写出的附件。用 `cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test disk_cache` 核对视频、字幕和下载的占用，以及清缓存时活动会话和离线文件的读取。
