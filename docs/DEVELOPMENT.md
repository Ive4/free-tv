# 客户端开发指南

[返回项目首页](../README.md)

本文面向参与客户端开发的贡献者。插件作者请先阅读[插件开发教程](developers/index.md)。

## 技术与目录

| 层 | 技术 |
| --- | --- |
| 应用框架 | Rust、Tauri 2 |
| 界面 | React、TypeScript、Vite、Tailwind CSS |
| 播放组件 | hls.js |
| 网络 | reqwest、rustls |

```text
src/                    界面、交互、状态管理与组件
src-tauri/              原生能力与 Rust 实现
scripts/                开发、构建与验证脚本
tests/                  本地测试页面与回归用例
docs/                   技术说明与维护记录
```

## 本地开发

基础环境：Node.js 22、pnpm 10、Rust 1.90 或更高版本，以及目标平台所需的 Tauri 开发环境。

```bash
pnpm install --frozen-lockfile
pnpm dev             # 前端开发
pnpm app:dev         # 桌面应用开发
pnpm build           # 类型检查与前端构建
pnpm app:build       # 桌面应用构建与打包
```

各平台配置位于 `src-tauri/tauri*.conf.json`。移动端及 macOS 开发需要相应平台的 SDK 和工具链。

在 Windows x64 上使用 Visual Studio C++ 生成工具和 Rustup 的 `stable-x86_64-pc-windows-msvc` 工具链。安装依赖后，从项目根目录运行 `pnpm windows:build`。构建临时目录会在命令结束后清理。默认可在 `src-tauri/target/x86_64-pc-windows-msvc/release/bundle/` 找到两个产物。

- `nsis/free-tv_<版本>_x64-setup.exe` 是安装包。
- `portable/free-tv_<版本>_x64_portable.zip` 是免安装包。解压后运行 `FreeTV.exe`。

Android 构建另需 JDK 17、Android SDK / NDK 和 libclang。设置 `JAVA_HOME`、`ANDROID_HOME`、`NDK_HOME`，并让 `LIBCLANG_PATH` 指向 libclang 动态库所在目录；插件引擎会使用 NDK 头文件生成 Android 绑定。首次运行 `pnpm tauri android init --ci`，随后可用 `pnpm tauri android build --debug --target x86_64 --apk --ci` 构建模拟器安装包（ARM64 设备将目标改为 `aarch64`）。

同一 Android APK 在 Android TV 上自动进入电视模式。用 `pnpm test:plugins --android-tv` 检查浏览器中的遥控器导航，`BROWSER_EXECUTABLE` 可指定 Chromium 浏览器路径。验证设备时，从电视的应用列表启动 FreeTV，用遥控器完成片源导入、搜索、播放、选集和续播，并检查返回关闭面板后是否恢复原焦点。播放进度条按确认进入调节，再用左右键每次快退或快进 5 秒。

- exFAT 等不支持符号链接的文件系统需保留 `.npmrc` 中的 `node-linker=hoisted`；部分原生构建步骤仍可能受文件系统限制。
- 依赖安装脚本的允许列表见 `package.json` 与 `pnpm-workspace.yaml`。
- 验证命令及当前支持范围见[实现进度](plugin-protocol/IMPLEMENTATION.md)。

## 开发者文档站

```bash
pnpm docs:build
pnpm docs:test
pnpm docs:preview
```

默认预览地址为 `http://127.0.0.1:4174/free-tv/`。静态页面、示例与公开 Agent 技能包输出到 `dist-docs/`。
Pages 配置与部署步骤见[文档站部署说明](developers/deployment.md)。

## 进一步阅读

- [插件开发教程](developers/index.md)：编写内容源或解析器插件。
- [插件协议](plugin-protocol/README.md)：接口与数据约定。
- [当前支持范围](developers/status.md)：实现状态与平台验证边界。
