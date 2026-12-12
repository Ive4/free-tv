import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  copyFileSync,
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  statSync,
} from "node:fs";
import { createRequire } from "node:module";
import { homedir } from "node:os";
import { delimiter, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { brotliDecompressSync } from "node:zlib";
import AdmZip from "adm-zip";

const require = createRequire(import.meta.url);
const tauriCli = require.resolve("@tauri-apps/cli/tauri.js");
const root = fileURLToPath(new URL("../", import.meta.url));
const windows = process.platform === "win32";
const tauriDir = join(root, "src-tauri");
const targetDir = resolve(tauriDir, process.env.CARGO_TARGET_DIR || "target");

function firstExisting(candidates) {
  return candidates.find(candidate => candidate && existsSync(candidate));
}

function sortedDirs(dir) {
  if (!dir || !existsSync(dir)) return [];
  return readdirSync(dir, { withFileTypes: true })
    .filter(entry => entry.isDirectory())
    .map(entry => entry.name)
    .sort((a, b) => b.localeCompare(a, undefined, { numeric: true }));
}

function resolveSdk() {
  const localAppData = process.env.LOCALAPPDATA || "";
  const home = homedir();
  const candidates = [
    process.env.ANDROID_HOME,
    process.env.ANDROID_SDK_ROOT,
    windows ? "D:\\Java\\Android\\Sdk" : undefined,
    windows && localAppData ? join(localAppData, "Android", "Sdk") : undefined,
    process.platform === "darwin" ? join(home, "Library", "Android", "sdk") : undefined,
    process.platform === "linux" ? join(home, "Android", "Sdk") : undefined,
  ];
  const sdk = candidates.find(
    dir => dir && existsSync(join(dir, "platforms")) && existsSync(join(dir, "build-tools")),
  );
  if (!sdk) {
    throw new Error("未找到完整 Android SDK（需包含 platforms 与 build-tools），请设置 ANDROID_HOME。");
  }
  return sdk;
}

function resolveAndroidToolchain() {
  const sdk = resolveSdk();
  const ndkRoot = join(sdk, "ndk");
  const ndk = firstExisting([
    process.env.NDK_HOME,
    process.env.ANDROID_NDK_HOME,
    join(ndkRoot, "28.2.13676358"),
    ...sortedDirs(ndkRoot).map(ver => join(ndkRoot, ver)),
  ]);
  if (!ndk) {
    throw new Error(`未在 ${ndkRoot} 下找到 Android NDK，请设置 NDK_HOME。`);
  }

  const buildToolsRoot = join(sdk, "build-tools");
  const buildTools = firstExisting([
    join(buildToolsRoot, "36.0.0"),
    ...sortedDirs(buildToolsRoot).map(ver => join(buildToolsRoot, ver)),
  ]);
  if (!buildTools) {
    throw new Error(`未在 ${buildToolsRoot} 下找到 Android build-tools。`);
  }

  const cmakeRoot = join(sdk, "cmake");
  const ninjaName = windows ? "ninja.exe" : "ninja";
  const cmakeBin = sortedDirs(cmakeRoot)
    .map(ver => join(cmakeRoot, ver, "bin"))
    .find(dir => existsSync(join(dir, ninjaName)));

  const javaHome = firstExisting([process.env.JAVA_HOME]);
  const libclangPath = firstExisting([
    process.env.LIBCLANG_PATH,
    windows && process.env.LOCALAPPDATA
      ? join(process.env.LOCALAPPDATA, "FreeTV", "build-tools", "libclang-23.1.5")
      : undefined,
  ]);

  const llvmPrebuiltRoot = join(ndk, "toolchains", "llvm", "prebuilt");
  const hostTag = firstExisting([
    windows ? join(llvmPrebuiltRoot, "windows-x86_64") : undefined,
    process.platform === "darwin" ? join(llvmPrebuiltRoot, "darwin-x86_64") : undefined,
    join(llvmPrebuiltRoot, "linux-x86_64"),
    ...sortedDirs(llvmPrebuiltRoot).map(tag => join(llvmPrebuiltRoot, tag)),
  ]);

  let clangArgs = "";
  if (hostTag) {
    const clangLibDir = join(hostTag, "lib", "clang");
    const clangVer = sortedDirs(clangLibDir)[0];
    const sysrootInclude = join(hostTag, "sysroot", "usr", "include").replaceAll("\\", "/");
    if (clangVer) {
      const resourceDir = join(clangLibDir, clangVer).replaceAll("\\", "/");
      // Standalone libclang lacks NDK Clang's builtin stddef.h and sysroot headers for bindgen.
      clangArgs = [
        `-resource-dir=${resourceDir}`,
        `-isystem ${resourceDir}/include`,
        `-isystem ${sysrootInclude}`,
        `-isystem ${sysrootInclude}/aarch64-linux-android`,
      ].join(" ");
    }
  }

  return { sdk, ndk, buildTools, cmakeBin, javaHome, libclangPath, clangArgs };
}

function cargoCacheRoots() {
  const roots = [targetDir];
  const cargoConfig = join(homedir(), ".cargo", "config.toml");
  if (existsSync(cargoConfig)) {
    const text = readFileSync(cargoConfig, "utf8");
    const match = text.match(/^\s*build-dir\s*=\s*["']([^"']+)["']/m);
    if (match) {
      const configured = match[1].replace(/\/?\{[^}]+\}.*$/, "");
      if (configured && existsSync(configured)) roots.unshift(resolve(configured));
    }
  }
  return [...new Set(roots)];
}

function findBoringSslOutputs(baseDir, depth, results) {
  const candidate = join(baseDir, "aarch64-linux-android", "release", "build", "boring-sys");
  if (existsSync(candidate)) {
    for (const hashDir of sortedDirs(candidate)) {
      const outDir = join(candidate, hashDir, "out");
      const crypto = join(outDir, "build", "libcrypto.a");
      const ssl = join(outDir, "build", "libssl.a");
      const header = join(outDir, "boringssl", "include", "openssl", "x509v3.h");
      if (existsSync(crypto) && existsSync(ssl) && existsSync(header)) {
        results.push({ outDir, mtimeMs: statSync(crypto).mtimeMs });
      }
    }
  }
  if (depth <= 0 || !existsSync(baseDir)) return;
  for (const name of sortedDirs(baseDir)) {
    if (name === "aarch64-linux-android" || name === "debug" || name === "release") continue;
    findBoringSslOutputs(join(baseDir, name), depth - 1, results);
  }
}

/** Reuse built BoringSSL static archives because boring-sys 5.2 re-runs CMake with mismatched compiler paths on Windows NDK. */
function ensurePrebuiltBoringSsl(cacheDir) {
  const cachedCrypto = join(cacheDir, "lib", "libcrypto.a");
  const cachedSsl = join(cacheDir, "lib", "libssl.a");
  const cachedHeader = join(cacheDir, "include", "openssl", "x509v3.h");
  if (existsSync(cachedCrypto) && existsSync(cachedSsl) && existsSync(cachedHeader)) {
    return cacheDir;
  }

  const hits = [];
  for (const cacheRoot of cargoCacheRoots()) {
    findBoringSslOutputs(cacheRoot, 3, hits);
  }
  if (!hits.length) return undefined;

  hits.sort((a, b) => b.mtimeMs - a.mtimeMs);
  const { outDir } = hits[0];
  mkdirSync(join(cacheDir, "lib"), { recursive: true });
  copyFileSync(join(outDir, "build", "libcrypto.a"), cachedCrypto);
  copyFileSync(join(outDir, "build", "libssl.a"), cachedSsl);
  cpSync(join(outDir, "boringssl", "include"), join(cacheDir, "include"), {
    recursive: true,
    force: true,
  });
  return cacheDir;
}

function cleanStaleLegacyNativeLibs() {
  const jniLibsDir = join(tauriDir, "gen", "android", "app", "src", "main", "jniLibs");
  for (const abi of ["arm64-v8a", "armeabi-v7a", "x86_64"]) {
    rmSync(join(jniLibsDir, abi, "libhuangguo_client_lib.so"), { force: true });
  }
}

function applyPrebuiltBoringSslEnv(env, prebuiltDir) {
  return {
    ...env,
    BORING_BSSL_PATH_aarch64_linux_android: undefined,
    "BORING_BSSL_PATH_aarch64-linux-android": prebuiltDir,
    "BORING_BSSL_INCLUDE_PATH_aarch64-linux-android": join(prebuiltDir, "include"),
    "BORING_BSSL_ASSUME_PATCHED_aarch64-linux-android": "1",
  };
}

function runTauri(args, env) {
  return spawnSync(process.execPath, [tauriCli, ...args], {
    cwd: root,
    env,
    stdio: "inherit",
  });
}

function runApksigner(buildTools, javaHome, args, env) {
  const jar = join(buildTools, "lib", "apksigner.jar");
  if (existsSync(jar)) {
    const javaBin = javaHome ? join(javaHome, "bin", windows ? "java.exe" : "java") : "java";
    const result = spawnSync(javaBin, ["-jar", jar, ...args], { cwd: root, env, stdio: "inherit" });
    if (result.error) throw result.error;
    if (result.status !== 0) {
      throw new Error(`apksigner exited with status ${result.status ?? 1}.`);
    }
    return;
  }

  const bin = join(buildTools, windows ? "apksigner.bat" : "apksigner");
  const result = windows
    ? spawnSync(process.env.ComSpec || "cmd.exe", ["/d", "/c", bin, ...args], { cwd: root, env, stdio: "inherit" })
    : spawnSync(bin, args, { cwd: root, env, stdio: "inherit" });
  if (result.error) throw result.error;
  if (result.status !== 0) {
    throw new Error(`apksigner exited with status ${result.status ?? 1}.`);
  }
}

function sha256File(file) {
  return createHash("sha256").update(readFileSync(file)).digest("hex");
}

function extractHtmlAssets(html) {
  const assets = new Set();
  for (const match of html.matchAll(/(?:src|href)=["'](\/assets\/[^"']+)["']/g)) {
    assets.add(match[1]);
  }
  return [...assets].sort();
}

function parseCargoDepfilePaths(depfileText) {
  const paths = new Set();
  for (const rawLine of depfileText.split(/\r?\n/)) {
    const sep = rawLine.indexOf(": ");
    const deps = sep >= 0 ? rawLine.slice(sep + 2) : rawLine;
    for (const token of deps.replaceAll("\\ ", "\0").split(/\s+/)) {
      const path = token.replaceAll("\0", " ").trim();
      if (path) paths.add(path);
    }
  }
  return [...paths];
}

/** Verify the built Android TV APK embeds the current compiled index.html and its assets. */
export function verifyApkEmbeddedIndexHtml({ apkPath, distIndexPath, depfilePath }) {
  if (!existsSync(distIndexPath)) {
    throw new Error(`APK 校验失败：缺少前端入口文件 ${distIndexPath}。`);
  }
  const distHtml = readFileSync(distIndexPath, "utf8");
  if (!distHtml.trim()) {
    throw new Error(`APK 校验失败：前端入口文件为空 ${distIndexPath}。`);
  }
  const distAssets = extractHtmlAssets(distHtml);
  if (!distAssets.length) {
    throw new Error(`APK 校验失败：${distIndexPath} 中未引用任何 /assets/ 资源。`);
  }

  if (!existsSync(depfilePath)) {
    throw new Error(`APK 校验失败：缺少 Cargo 依赖文件 ${depfilePath}。`);
  }
  const depPaths = parseCargoDepfilePaths(readFileSync(depfilePath, "utf8"));
  if (!depPaths.some(p => /[\\/]dist[\\/]index\.html$/i.test(p))) {
    throw new Error(`APK 校验失败：${depfilePath} 未记录 dist/index.html 依赖。`);
  }
  const codegenHtmls = depPaths.filter(p => /[\\/]tauri-codegen-assets[\\/][0-9a-f]+\.html$/i.test(p));
  if (codegenHtmls.length !== 1) {
    throw new Error(
      `APK 校验失败：预期 ${depfilePath} 记录 1 个 tauri-codegen-assets/*.html，实际为 ${codegenHtmls.length} 个。`,
    );
  }
  const codegenHtmlPath = codegenHtmls[0];
  if (!existsSync(codegenHtmlPath)) {
    throw new Error(`APK 校验失败：缺少编译期缓存的 HTML 资源 ${codegenHtmlPath}。`);
  }

  const compressedHtml = readFileSync(codegenHtmlPath);
  if (!compressedHtml.length) {
    throw new Error(`APK 校验失败：编译期缓存 HTML 为空 ${codegenHtmlPath}。`);
  }
  let embeddedHtml;
  try {
    embeddedHtml = brotliDecompressSync(compressedHtml).toString("utf8");
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    throw new Error(`APK 校验失败：无法解压编译期 HTML ${codegenHtmlPath}: ${message}`);
  }

  const embeddedAssets = extractHtmlAssets(embeddedHtml);
  if (!embeddedHtml.includes('<div id="root">') || !embeddedAssets.length) {
    throw new Error(`APK 校验失败：编译期 HTML 内容异常（缺少 root 挂载点或资源引用）：${codegenHtmlPath}。`);
  }
  if (!distAssets.every(asset => embeddedAssets.includes(asset))) {
    throw new Error(
      `APK 校验失败：APK 内嵌 index.html 资源（${embeddedAssets.join(", ")}）与当前 dist/index.html（${distAssets.join(", ")}）不一致。`,
    );
  }

  if (!existsSync(apkPath)) {
    throw new Error(`APK 校验失败：未找到 APK 文件 ${apkPath}。`);
  }
  const zip = new AdmZip(apkPath);
  const soEntry = zip.getEntry("lib/arm64-v8a/libfree_tv_lib.so");
  if (!soEntry) {
    throw new Error(`APK 校验失败：${apkPath} 中缺少 lib/arm64-v8a/libfree_tv_lib.so。`);
  }
  const soBytes = soEntry.getData();
  if (!soBytes.includes(compressedHtml)) {
    throw new Error(
      `APK 校验失败：${apkPath} 内的 lib/arm64-v8a/libfree_tv_lib.so 未包含编译期压缩的 index.html（${codegenHtmlPath}）。`,
    );
  }
  const missingAsset = embeddedAssets.find(asset => !soBytes.includes(asset));
  if (missingAsset) {
    throw new Error(
      `APK 校验失败：${apkPath} 内的 lib/arm64-v8a/libfree_tv_lib.so 缺少内嵌资源路径 ${missingAsset}。`,
    );
  }

  return { codegenHtmlPath, embeddedAssets, soBytesLength: soBytes.length };
}

function main() {
  const toolchain = resolveAndroidToolchain();
  mkdirSync(targetDir, { recursive: true });
  const resolvedTarget = realpathSync(targetDir);
  const buildTemp = mkdtempSync(join(resolvedTarget, "android-tv-build-"));
  const prebuiltBsslCache = join(resolvedTarget, "prebuilt-bssl-arm64");

  try {
    const extraPath = [
      toolchain.cmakeBin,
      toolchain.buildTools,
      join(toolchain.sdk, "platform-tools"),
      toolchain.javaHome && join(toolchain.javaHome, "bin"),
    ].filter(Boolean);

    let buildEnv = {
      ...process.env,
      TEMP: buildTemp,
      TMP: buildTemp,
      ANDROID_HOME: toolchain.sdk,
      ANDROID_SDK_ROOT: toolchain.sdk,
      NDK_HOME: toolchain.ndk,
      ANDROID_NDK_HOME: toolchain.ndk,
      CMAKE_GENERATOR: "Ninja",
      ...(toolchain.javaHome ? { JAVA_HOME: toolchain.javaHome } : {}),
      ...(toolchain.libclangPath ? { LIBCLANG_PATH: toolchain.libclangPath } : {}),
      PATH: [...extraPath, process.env.PATH || ""].filter(Boolean).join(delimiter),
    };

    if (toolchain.clangArgs) {
      for (const key of [
        "BINDGEN_EXTRA_CLANG_ARGS_aarch64_linux_android",
        "BINDGEN_EXTRA_CLANG_ARGS_aarch64-linux-android",
      ]) {
        if (!buildEnv[key]) buildEnv[key] = toolchain.clangArgs;
      }
    }

    cleanStaleLegacyNativeLibs();

    if (!existsSync(join(tauriDir, "gen", "android"))) {
      const init = runTauri(["android", "init", "--ci"], buildEnv);
      if (init.error) throw init.error;
      if (init.status !== 0) {
        throw new Error(`tauri android init exited with status ${init.status ?? 1}.`);
      }
    }

    let prebuiltDir = ensurePrebuiltBoringSsl(prebuiltBsslCache);
    if (prebuiltDir) {
      buildEnv = applyPrebuiltBoringSslEnv(buildEnv, prebuiltDir);
    }

    const buildArgs = ["android", "build", "--apk", "--split-per-abi", "--target", "aarch64"];
    let buildResult = runTauri(buildArgs, buildEnv);
    if (buildResult.error) throw buildResult.error;

    if (buildResult.status !== 0 && windows && !prebuiltDir) {
      prebuiltDir = ensurePrebuiltBoringSsl(prebuiltBsslCache);
      if (prebuiltDir) {
        console.log(`[android-tv] 复用首轮编译生成的 BoringSSL 静态库完成链接: ${prebuiltDir}`);
        buildEnv = applyPrebuiltBoringSslEnv(buildEnv, prebuiltDir);
        buildResult = runTauri(buildArgs, buildEnv);
        if (buildResult.error) throw buildResult.error;
      }
    }

    if (buildResult.status !== 0) {
      process.exitCode = buildResult.status ?? 1;
    } else {
      const releaseDir = join(tauriDir, "gen", "android", "app", "build", "outputs", "apk", "arm64", "release");
      const apks = existsSync(releaseDir)
        ? readdirSync(releaseDir).filter(name => name.includes("-release") && name.endsWith(".apk"))
        : [];
      if (apks.length !== 1) {
        throw new Error(`预期 arm64/release 下有 1 个 APK，实际找到 ${apks.length} 个。`);
      }
      const unsignedApk = join(releaseDir, apks[0]);
      const verification = verifyApkEmbeddedIndexHtml({
        apkPath: unsignedApk,
        distIndexPath: join(root, "dist", "index.html"),
        depfilePath: join(resolvedTarget, "aarch64-linux-android", "release", "libfree_tv_lib.d"),
      });
      console.log(
        `[android-tv] 已校验 APK 内嵌前端入口 index.html（${verification.embeddedAssets.join(", ")}）`,
      );

      const { version } = JSON.parse(readFileSync(join(tauriDir, "tauri.conf.json"), "utf8"));
      const artifactsDir = join(root, "build-artifacts.local");
      mkdirSync(artifactsDir, { recursive: true });
      const outApk = join(artifactsDir, `FreeTV_${version}_arm64-v8a_tv.apk`);

      const keystore = process.env.ANDROID_KEYSTORE_PATH || join(homedir(), ".android", "debug.keystore");
      if (!existsSync(keystore)) {
        throw new Error(`未找到签名密钥库: ${keystore}`);
      }
      const alias = process.env.ANDROID_KEY_ALIAS || "androiddebugkey";
      const storePass = process.env.ANDROID_KEYSTORE_PASSWORD || "android";
      const keyPass = process.env.ANDROID_KEY_PASSWORD || "android";

      runApksigner(
        toolchain.buildTools,
        toolchain.javaHome,
        [
          "sign",
          "--ks",
          keystore,
          "--ks-key-alias",
          alias,
          "--ks-pass",
          `pass:${storePass}`,
          "--key-pass",
          `pass:${keyPass}`,
          "--v4-signing-enabled",
          "false",
          "--out",
          outApk,
          unsignedApk,
        ],
        buildEnv,
      );
      runApksigner(toolchain.buildTools, toolchain.javaHome, ["verify", "--print-certs", outApk], buildEnv);

      const bytes = statSync(outApk).size;
      const mib = (bytes / (1024 * 1024)).toFixed(2);
      console.log(`[android-tv] 电视版 APK 已生成并验证通过: ${outApk}`);
      console.log(`[android-tv] 大小: ${bytes} bytes (${mib} MiB) | SHA-256: ${sha256File(outApk)}`);
    }
  } finally {
    const resolvedTemp = realpathSync(buildTemp);
    if (resolvedTemp !== buildTemp || dirname(resolvedTemp) !== resolvedTarget) {
      throw new Error(`Android TV 打包临时目录已变化：${buildTemp}`);
    }
    rmSync(resolvedTemp, { recursive: true, force: true });
  }
}

const isDirectRun =
  Boolean(process.argv[1]) &&
  existsSync(resolve(process.argv[1])) &&
  (() => {
    const entry = realpathSync(resolve(process.argv[1]));
    const self = realpathSync(fileURLToPath(import.meta.url));
    return windows ? entry.toLowerCase() === self.toLowerCase() : entry === self;
  })();

if (isDirectRun) {
  main();
}
