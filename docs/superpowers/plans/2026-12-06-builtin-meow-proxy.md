# HGhub 内置代理实施计划

> 按已确认的执行方式使用 `executing-plans` 或 `subagent-driven-development`，用复选框跟踪，每个任务独立验证后提交。

**目标** 在 Windows、macOS、Android 手机和 TV 中内置 meow-rs，支持单插件选路、直连与代理间自动切换、代理组内自动换节点及播放续播。

**结构** HPP 根据应用策略、插件偏好和请求目标选择实际出口。内置出口通过私有 SOCKS5 入口把现有 reqwest 请求接入同进程 meow。连接、缓存和媒体刷新以实际出口快照为准。

**技术栈** Tauri 2、Rust、Tokio、reqwest、meow-rs、React、Playwright。

**设计** [HGhub 内置代理](../specs/2026-12-06-builtin-meow-proxy-design.md) · [已实现的单插件代理](../specs/2026-12-06-per-plugin-proxy-design.md)

## 约束

- 基于已合入的 `e58a211` 单插件代理实现。执行前按 [AGENTS.md](../../../AGENTS.md) 复核 HPP 01–09 及当前支持状态，把实现和受影响公开资料放在同一交付批次。
- 开始实现时核对并行的电视、遥控与播放改动。当前有重叠文件在编辑时，从含单插件代理实现的已提交基线创建隔离工作树，按所选执行方式带入这份计划。
- Ive4 维护的 meow-rs `0.30.0`，提交 `fc3bc4db193fda13bfe382f19ea3954d60091f5d`，上游 Rust 最低版本 1.91。首轮构建使用其固定工具链 1.98.1，同步记录校验过的项目最低版本与原生工具。锁定依赖并保留 MIT 许可和归属声明。[上游工具链](https://github.com/Ive4/meow-rs/blob/fc3bc4db193fda13bfe382f19ea3954d60091f5d/rust-toolchain.toml)
- 现有目标为 Windows x64、macOS Apple Silicon／Intel／通用版、Android `arm64-v8a`／`armeabi-v7a`／`x86_64` 及 API 24。按既有工作流打包。Linux 和 iOS 继续用现有应用代理来源。
- 宿主显式使用本机动态端口和进程内凭据。保持系统代理、VPN、路由表和系统 DNS 原样。HPP JS 接口、插件和解析器归属、原生网页登录边界沿用既有契约。
- 自动换出口限连接阶段的无请求体 `GET`／`HEAD`，整次请求至多一次。组内至多尝试一个可用备用节点。耗时、取消、限速、网络政策和一轮故障一次共享刷新由既有宿主边界约束。

## 文件结构

| 文件 | 职责 |
| --- | --- |
| `src-tauri/crates/hpp/src/proxy/embedded.rs`、`proxy/ingress.rs` | 验证并编译配置，绑定实际 meow 出站适配器，按需运行带鉴权的私有入口 |
| `src-tauri/crates/hpp/src/proxy.rs`、`proxy/auto.rs`、`ipc.rs`、`manager.rs` | 保存代理来源及策略，记录已成功的路径，复用插件选择和设置命令 |
| `src-tauri/crates/hpp/src/network.rs`、`network/api.rs`、`network_policy.rs` | 选择可拨号路径，保留可判别的连接错误，接入 HTTP、重定向和缓存 |
| `src-tauri/crates/hpp/src/media.rs`、`media/{refresh,probe,preload,playlists,disk}.rs`、`distribution.rs`、`content_snapshot.rs`、`source_health.rs` | 传播有效出口，按媒体会话的版本恢复播放，保持缓存和检测的归属 |
| `src/plugins/{ProxySettings,HostContext}.tsx`、`src/plugins/client.ts`、`src/pages/Plugins.tsx`、`src-tauri/src/{lib,plugins}.rs` | 应用代理面板、插件代理选项、YAML 导入与电视输入 |
| `src-tauri/{Cargo.toml,Cargo.lock}`、`src-tauri/crates/hpp/{Cargo.toml,Cargo.lock}`、`.github/workflows/release.yml` | 依赖及各目标构建；保留现有发布触发方式 |

## 评审重点

- 常见 YAML 带 `tun`、`allow-lan`、DNS 监听或外部控制器时，应用只启动私有入口。依赖不可用外部 provider 的规则在保存前报错。见任务 1。
- 旧配置默认直连但个别插件已选择自定义代理时，迁移并重新打开应用后两个选择继续生效。见任务 2。
- 302 的目标发生拨号失败时，即使 `retry: 0` 也能在连接阶段换路，原 302 请求只发一次。见任务 3。
- 同一播放提供者的不同目标命中不同规则组或 `DIRECT` 时，局部出口变化不会把其他请求带到错误路径。见任务 4。
- 带凭据的订阅地址在电视上可由已配对手机填写，临时网页和配置同步只得到授权范围内的数据。见任务 5。

### Task 1: 嵌入 meow 并验证私有拨号

**文件** 新建 `src-tauri/crates/hpp/src/proxy/{embedded,ingress}.rs`、`src-tauri/resources/licenses/meow-rs-MIT.txt`，修改 `proxy.rs`、两级 Cargo manifest 与 lockfile。

**接口** `async fn EmbeddedProfile::from_yaml(yaml: &str) -> Result<Self>` 构建已验证配置。`async fn EmbeddedProfile::prepare(&self, target: &Url, strict: bool, preference: &NodePreference, cancel: &CancellationToken) -> Result<PreparedDial>` 绑定目标和出站适配器。`PreparedDial` 包含目标 authority、已校验地址、实际所选链路（可确定时）及绑定的适配器。`async fn PrivateIngress::bind(cancel: CancellationToken) -> Result<Self>` 创建回环入口，`fn PrivateIngress::authorize(&self, dial: Arc<PreparedDial>) -> Result<ProxyLease>` 返回仅由宿主保留的 SOCKS5 鉴权租约。

- [ ] 写 `proxy::embedded::tests::real_meow_dials_only_validated_target`。通过受控 SOCKS5 出站节点请求本地源站，断言源站记录的出口和 IP 与拨号绑定一致。同一租约用错目标、使用错误密码或未鉴权均拒绝。核对 HTTPS 源站收到原 Host/SNI，证书仍校验原域名。
- [ ] 写 `proxy::embedded::tests::rejects_external_dependencies_and_ignores_system_listeners`。输入含 TUN、DNS 监听和控制器的 YAML，断言运行配置只有私有入口。输入必要的远端 provider，断言构建失败，错误中没有凭据和订阅 URL。
- [ ] 运行 `cargo test --locked --manifest-path src-tauri/crates/hpp/Cargo.toml --lib proxy::embedded::tests`，确认红灯来自新入口尚未实现。
- [ ] 加入 HPP `builtin-proxy` feature，仅在 Windows、macOS、Android 的 Tauri 依赖上启用。使用锁定的 `meow-config`、`meow-tunnel`、`meow-common` 与实际需要的出站 feature，保留 HTTP/SOCKS5 作为真实测试节点。优先以 `ss`、`trojan`、`vless`、`vmess`、`hysteria2` 验证常用协议的编译，再以真实拨号结果确定公开支持范围。两级 Cargo manifest 声明经验证的 Rust 最低版本，更新并锁定两级 Cargo 依赖。
- [ ] 解析后取自包含节点、组、规则及实 IP DNS 配置，用 `meow_config::build_config` 与 `Tunnel::update_routing` 构建出站。先按原域名和已核验地址匹配规则，再给实际出站传已核验 IP。`DIRECT`、`REJECT` 依用户规则处理。
- [ ] SOCKS5 使用 `fast-socks5 = "=1.0.0"` 的 `accept_password_auth`、`read_command` 和应答 API，复用协议解析。只接受与租约 authority 对应的 TCP CONNECT。以 `socks5h` 接入 reqwest，停止时释放监听、租约和已完成的任务。错误按可判别的连接原因返回。[SOCKS5 服务端接口](https://docs.rs/fast-socks5/1.0.0/fast_socks5/server/struct.Socks5ServerProtocol.html)
- [ ] 重跑单测，实际记录 meow 经过测试节点的请求。在 Android 构建环境用 NDK 28.2.13676358 的 `armv7a-linux-androideabi24-clang` 作 linker，运行 `cargo +1.98.1 test --locked --manifest-path src-tauri/crates/hpp/Cargo.toml --features builtin-proxy --target armv7-linux-androideabi --lib --no-run`，链接实际引用 meow 的测试二进制。记录 Windows、Android 原生库链接证据与 CMake、NDK、Rust 版本。完成后提交 `feat(proxy): embed meow with private authenticated dialing`。

### Task 2: 代理配置持久化与正常请求接入

**文件** `src-tauri/crates/hpp/src/{proxy,ipc,manager,network,distribution}.rs`、`tests/per_plugin_proxy.rs`。

**接口** 此任务的应用策略为 `ProxyPolicy::{Direct, Proxy}`，来源为 `Source::{System, Custom, Builtin}`。`proxy.get` 返回 `{source, policy, url, builtinAvailable, profile}`，`profile` 只含名称、导入方式和组／节点信息。`proxy.prepare({ input })` 接受 `{ kind: "yaml", yaml, name }`、`{ kind: "subscription", url }` 或 `{ kind: "refresh" }`，返回 `{ draftId, profile }`。`proxy.set` 与 `proxy.test` 复用草稿，保存参数为 `{source, policy, url?, draftId?, nodes?}`，测试额外提供 `target`。`nodes` 按组名保存 `{ mode: "auto" }` 或 `{ mode: "fixed", node }`。

- [ ] 扩展 `per_plugin_proxy` 的真实宿主夹具，断言旧 `enabled: false` 与 `source: custom` 读成 `policy: direct` 且地址保留，单插件 `proxy` 仍经该自定义出口。导入并选择内置后，断言单插件使用 meow、跟随应用的另一个插件直连。断言失败导入、失败持久化和草稿测试都保留已保存选择，重启读回有效配置。
- [ ] 运行 `cargo test --locked --manifest-path src-tauri/crates/hpp/Cargo.toml --features builtin-proxy --test per_plugin_proxy`，确认红灯对应新配置与命令。
- [ ] 在 `proxy.rs` 迁移两种旧格式。由本地状态持有唯一有效 profile 和当前设置草稿，订阅读取复用 `Network` 的地址、重定向、响应大小与时间检查。真实测试目标使用草稿实例，状态锁只覆盖持久化及原子替换。设置返回摘要，保存节点或配置产生新修订。首次实际选用内置时启动私有入口。连接池条目保留任务 1 的租约直到回收。
- [ ] 把 `Route::Builtin` 接入 `Network::client` 和宿主分发。从实际已绑定的节点链与配置修订得到缓存身份。动态节点链无法预先确认时跳过跨请求复用。暂时兼容旧 IPC 的 `enabled` 请求、`enabled` 应用设置响应和清单中的 `defaultProxyEnabled`，直到任务 5 迁完界面和现有脚本。
- [ ] 重跑 `per_plugin_proxy`，验证系统、自定义、内置和直连观察值都符合优先级表。通过后提交 `feat(proxy): configure built-in proxy as an application source`。

### Task 3: 宿主自动选路与节点故障切换

**文件** 新建 `src-tauri/crates/hpp/src/proxy/auto.rs`，修改 `proxy.rs`、`proxy/embedded.rs`、`network.rs`、`network/api.rs`、`network_policy.rs`、`ipc.rs`、`manager.rs`、两级 Cargo lockfile 及 HPP manifest，新增 `tests/proxy_failover.rs`。

**接口** 加入 `ProxyPolicy::Auto` 和 `PluginMode::Auto`，清单返回 `proxyMode`、`defaultProxyPolicy`。`RequestRoutePlan` 捕获生效策略、配置修订、已尝试出口和单次切换额度。`Network::request_routed` 沿用 `request_with_validator` 的目标、方法、头、正文、Cookie、跟随跳转、队列、取消与验证器参数，将 `&Route` 换为 `&mut RequestRoutePlan`，返回 `Result<RoutedResponse>`。`RoutedResponse { response: reqwest::Response, route: Route }` 把实际路径传给缓存和媒体调用方。

- [ ] 写 `proxy_failover` 真实 HTTP 场景。首次直连故障后代理成功，第二次从同插件、同 origin 直接使用已成功路径。单独记录 A/B 插件与两个 origin，断言状态互不覆盖。旧请求乱序返回不能覆盖当前成功路径。无有效代理时同一直连候选只连接一次。
- [ ] 同一组测试断言源站 `302` 已成功时请求计数等于 `1`，即使 `retry: 0` 也只对目标连接切一次出口。测试 `POST`、证书失败、策略拦截、目标 401/403/429、取消和期限耗尽，确认没有跨出口流量。主用节点故障时，实际记录一个备用节点拨号，固定节点按选择执行，备用尝试用尽后由宿主策略决定是否合法尝试另一出口。
- [ ] 运行 `cargo test --locked --manifest-path src-tauri/crates/hpp/Cargo.toml --features builtin-proxy --test proxy_failover`，根据源站和各节点的连接记录确认红灯。
- [ ] 在 `proxy/auto.rs` 按提供者、origin、策略及配置修订维护有界的成功记录。宿主分发使用独立记录。应用默认或单插件可选自动，固定策略从头确定出口。系统模式复用锁中 `hyper-util` 的 `client-proxy-system` matcher，保留既有 `HGHUB_PROXY`、平台固定代理和 `NO_PROXY` 的匹配先后，同一路径只算一次。[现有代理实现](../../../src-tauri/crates/hpp/src/proxy.rs)
- [ ] 在网络层区分拨号/DNS、超时、证书、策略拒绝及已发送目标 HTTP 的情况。能证明未发送目标请求的当前跳才允许切换，整次请求共享一次直连／代理切换额度。节点组选用已绑定的优先节点，失效时至多重选一个符合组策略的备用，保持现有连接、取消和请求总期限。后续 HTTP 重试沿用 HPP 规则。按 `RoutedResponse.route` 重新取正确的验证器和缓存命名，避免旧路径的 `304` 影响新路径。
- [ ] 重跑 `proxy_failover` 与 `per_plugin_proxy`，确认真实拨号、写请求计数和重定向计数。通过后提交 `feat(proxy): add bounded route and node failover`。

### Task 4: 播放续播与出口隔离

**文件** `src-tauri/crates/hpp/src/media.rs`、`media/{refresh,probe,preload,playlists,disk}.rs`、`distribution.rs`、`content_snapshot.rs`、`source_health.rs`、`manager.rs`、`runtime.rs`、`native.rs`。扩展 `tests/{transport,playback_performance,source_health,proxy_failover}.rs`。

**接口** `Session` 保存按提供者和匹配策略划分的 `PlaybackRoutes`，请求走 `Network::request_routed` 并记录实际 `Route`。同一媒体会话和版本复用 `PluginManager::refresh_media(id, version, request_id)`；它使用已更新的相关路径重新执行现有取流链。

- [ ] 让 HLS 清单和 MP4 签名绑定出口，同时中断多个分片，断言同一媒体版本只发起一次 `reason: "refresh"`，解析器收到同样的刷新原因，换出口后恢复播放位置。让源封面直连、解析器视频走一个 meow 组、同提供者的另一个媒体目标匹配不同规则，断言它们实际出站各自遵守资源归属和规则。
- [ ] 同一 URL 经不同节点返回不同字节和 ETag，断言 HTTP、图片、字幕、HLS、预取及 MP4 起播缓存各读各的字节；节点切换时旧清单或局部 Range 不拼进新流。片源检测记录实际路径，旧检测结果迟到时不覆盖新路径状态。
- [ ] 运行 `cargo test --locked --manifest-path src-tauri/crates/hpp/Cargo.toml --features builtin-proxy --test proxy_failover --test transport --test playback_performance --test source_health --test disk_cache`，验证新增用例在接续逻辑缺失时失败。
- [ ] 从已登记的资源提供者出发捕获有效路径。媒体和分发消费者使用请求返回的实际路径，外层缓存和检测也记录实际路径。外层结果无法确定实际路径时跳过跨路径复用。通过既有 `call_scoped` 的调用上下文传递该会话的 `PlaybackRoutes`，共享刷新只替换失败的提供者／规则组，目标的 DNS 和规则继续各自验证。迁完调用方后删除旧选路入口。
- [ ] 重跑上述 Rust 测试。通过后提交 `feat(media): resume playback on proxy failover`。

### Task 5: 设置、配置导入与电视输入

**文件** `src/plugins/{ProxySettings,HostContext}.tsx`、`src/plugins/client.ts`、`src/pages/Plugins.tsx`、`src-tauri/src/{plugins,lib}.rs`、`scripts/{test-preferences,test-android-tv}.mjs`，按现有设置布局更新相关样式。

**接口** `ProxySource = "system" | "custom" | "builtin"`，`ProxyPolicy = "direct" | "proxy" | "auto"`，`PluginProxyMode = "default" | ProxyPolicy`。资料摘要与本机配置分型。Tauri `pick_proxy_yaml(app: AppHandle) -> Result<Option<ProxyDraftView>>` 复用现有文件选择与本地读取边界，读取有界 YAML 并返回任务 2 的草稿摘要。

- [ ] 扩展 `testPreferences` 和 `testAndroidTv`。断言保存应用「内置代理 ＋ 自动」后重开仍显示，单插件分别可选跟随应用、直连、使用代理、自动。测试草稿失败后保存值不变；电视遥控器可完成打开、选择和保存；只允许已授权的配对手机填入被标为私密的订阅地址。
- [ ] 构建带 feature 的宿主 `cargo build --locked --manifest-path src-tauri/crates/hpp/Cargo.toml --features builtin-proxy --example dev_host`，分别运行 `node scripts/test-plugins.mjs --preferences` 和 `node scripts/test-plugins.mjs --android-tv`，确认红灯对应新增选项或交互。
- [ ] 在 `ProxySettings` 加入内置来源、默认选路和自动／固定节点选项。复用 `proxy.get`、`proxy.set`、`proxy.test`，通过新命令导入本地 YAML 或创建订阅草稿。订阅输入沿用 `data-tv-fill-private` 的配对输入权限。插件详情使用 `defaultProxyPolicy` 显示规则，保存成功后走现有 `hpp.proxy.changed` 刷新。迁完界面和相关测试后移除临时 IPC 兼容字段，继续支持旧磁盘配置迁移。
- [ ] 重跑 `pnpm build`、带 feature 的测试宿主构建及两个新增浏览器用例。再运行 `node scripts/test-plugins.mjs --frontend` 和 `node scripts/test-plugins.mjs --experience` 检查原有入口。通过后提交 `feat(settings): expose built-in proxy and automatic routing`。

### Task 6: 发布矩阵与公开资料验收

**文件** `.github/workflows/release.yml`、`src-tauri/tauri.conf.json`、HPP `03-host-rules.md`、`04-host-api.md`、`08-frontend.md`、`09-media-transport.md`、`IMPLEMENTATION.md`，以及 `docs/developers/{status,testing}.md`。

- [ ] 在现有 release 矩阵固定已验证的 Rust 和原生工具，随包打入任务 1 的许可证。Windows 跑 `pnpm windows:build`，macOS 跑 `pnpm tauri build --config src-tauri/tauri.macos.conf.json --target <矩阵目标>`，分别使用 `aarch64-apple-darwin`、`x86_64-apple-darwin`、`universal-apple-darwin`。Android 跑 `pnpm tauri android build --apk --split-per-abi --target aarch64 armv7 x86_64`。核对产物架构、签名和原生库加载，记录 API 24 与各 ABI 的覆盖。
- [ ] 用对应安装包分别走通 Windows、macOS、Android 手机和 Android TV 的导入、自动选路、主用节点断开、续播、显式直连及重启。Android TV 覆盖遥控器和已配对手机填字。用受控节点日志核对实际出口，比较系统代理和路由设置前后的值。区分编译、安装、模拟器和实体设备结果。
- [ ] 按实际支持范围同步公开网络、重试、界面和媒体文档，更新开发者回归步骤与已验收平台。执行 `pnpm docs:build`、`pnpm docs:test`、`pnpm build` 和上述宿主回归。在 Linux 和 iOS 的相应构建环境验证原有代理模式构建可用。
- [ ] 核对设计与交付范围，清理本次临时配置、测试产物和工具文件，通过后提交 `docs(hpp): document built-in and automatic proxy routing`。源码推送获授权且涉及公开资料时，在对应提交上手动运行 `.github/workflows/docs.yml`，确认工作流成功并检查线上受影响页面。
