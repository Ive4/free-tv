import { spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync, writeFileSync } from "node:fs";
import { delimiter, dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { build } from "vite";
import { withHarmonyBuildLock } from "./build-harmony.mjs";
import { prepareRemoteSpeech } from "./prepare-remote-speech.mjs";

const root = fileURLToPath(new URL("../", import.meta.url));
const target = "aarch64-unknown-linux-ohos";
const sdk = process.env.DEVECO_SDK_HOME;
if (!sdk) throw new Error("将 DEVECO_SDK_HOME 指向 DevEco Studio 的 sdk 目录。");

await withHarmonyBuildLock(
  async () => {
    await prepareRemoteSpeech("harmony");

    const native = join(sdk, "default", "openharmony", "native");
    const sysroot = join(native, "sysroot").replaceAll("\\", "/");
    const windows = process.platform === "win32";
    const clang = join(native, "llvm", "bin", windows ? "clang.exe" : "clang");
    const clangxx = join(native, "llvm", "bin", windows ? "clang++.exe" : "clang++");
    const ar = join(native, "llvm", "bin", windows ? "llvm-ar.exe" : "llvm-ar");
    const cmakeBin = join(native, "build-tools", "cmake", "bin");
    const compilerResources = spawnSync(clang, ["-print-resource-dir"], { encoding: "utf8" });
    if (compilerResources.status !== 0) throw compilerResources.error ?? new Error(compilerResources.stderr);
    const targetDir = join(root, "src-tauri", "target", "harmony");
    const result = spawnSync("cargo", [
      ...(windows ? ["+stable-x86_64-pc-windows-msvc"] : []),
      "build", "--locked", "--manifest-path", "src-tauri/crates/remote-harmony/Cargo.toml", "--target", target, "--release",
    ], {
      cwd: root,
      stdio: "inherit",
      env: {
        ...process.env,
        PATH: [cmakeBin, process.env.PATH].join(delimiter),
        CARGO_TARGET_DIR: targetDir,
        CC_aarch64_unknown_linux_ohos: clang,
        CXX_aarch64_unknown_linux_ohos: clangxx,
        AR_aarch64_unknown_linux_ohos: ar,
        CMAKE_aarch64_unknown_linux_ohos: join(cmakeBin, windows ? "cmake.exe" : "cmake"),
        CMAKE_GENERATOR_aarch64_unknown_linux_ohos: "Ninja",
        CMAKE_TOOLCHAIN_FILE_aarch64_unknown_linux_ohos: join(native, "build", "cmake", "ohos.toolchain.cmake"),
        BORING_BSSL_SYSROOT_aarch64_unknown_linux_ohos: sysroot,
        BORING_BSSL_RUST_CPPLIB_aarch64_unknown_linux_ohos: "c++_shared",
        LIBCLANG_PATH: dirname(clang),
        BINDGEN_EXTRA_CLANG_ARGS_aarch64_unknown_linux_ohos: `--sysroot="${sysroot}" -resource-dir="${compilerResources.stdout.trim().replaceAll("\\", "/")}"`,
        CARGO_TARGET_AARCH64_UNKNOWN_LINUX_OHOS_LINKER: clang,
        CARGO_ENCODED_RUSTFLAGS: ["-C", "link-arg=--target=aarch64-linux-ohos", "-C", `link-arg=--sysroot=${sysroot}`].join("\x1f"),
      },
    });
    if (result.error) throw result.error;
    if (result.status !== 0) {
      process.exitCode = result.status ?? 1;
      return;
    }

    const bundle = await build({
      root,
      mode: "harmony",
      publicDir: false,
      resolve: { alias: { "@tauri-apps/api/core": join(root, "src/harmony/transport.ts") } },
      build: {
        write: false,
        assetsInlineLimit: 256 * 1024,
        modulePreload: false,
        rollupOptions: {
          input: join(root, "src/main.tsx"),
          output: { format: "iife", inlineDynamicImports: true },
        },
      },
    });
    const script = bundle.output.find(item => item.type === "chunk" && item.isEntry)?.code;
    const css = bundle.output.find(item => item.type === "asset" && item.fileName.endsWith(".css"))?.source;
    if (!script || !css) throw new Error("遥控页面构建缺少脚本或样式。");
    const style = typeof css === "string" ? css : new TextDecoder().decode(css);

    const main = join(root, "src-harmony/entry/src/main");
    const html = join(main, "resources/rawfile/remote.html");
    const concordLicense = join(main, "resources/rawfile/licenses/concord-GPL-3.0.txt");
    const icon = join(main, "resources/base/media/app_icon.png");
    const appIcon = join(root, "src-harmony/AppScope/resources/base/media/app_icon.png");
    const bridge = join(main, "cpp/lib/libhghub_remote_harmony.a");
    for (const file of [html, icon, appIcon, concordLicense, bridge]) mkdirSync(dirname(file), { recursive: true });
    for (const file of [icon, appIcon]) copyFileSync(join(root, "src-tauri/icons/128x128.png"), file);
    copyFileSync(join(root, "src-tauri/resources/licenses/concord-GPL-3.0.txt"), concordLicense);
    copyFileSync(join(targetDir, target, "release/libhghub_remote_harmony.a"), bridge);
    writeFileSync(html, `<!doctype html>
<html lang="zh-CN">
<head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: http://127.0.0.1:*; media-src blob: http://127.0.0.1:*; connect-src http://127.0.0.1:* https://api.github.com; worker-src blob:; form-action 'none'; frame-src 'none'">
<meta name="color-scheme" content="dark"><title>FreeTV</title>
<style>${style}</style></head>
<body><div id="root"></div><script>${script.replace(/<\/script/gi, "<\\/script")}</script></body>
</html>`);
  },
  { label: "HarmonyOS 构建" },
);
