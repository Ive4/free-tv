import { spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import {
  closeSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readFileSync,
  realpathSync,
  rmSync,
  statSync,
  writeFileSync,
  writeSync,
} from "node:fs";
import { delimiter, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../", import.meta.url));
const windows = process.platform === "win32";
const tauriDir = join(root, "src-tauri");
const targetDir = resolve(tauriDir, process.env.CARGO_TARGET_DIR || "target");
const harmonyDir = join(root, "src-harmony");
const buildProfilePath = join(harmonyDir, "build-profile.json5");
const hapOutputsDir = join(harmonyDir, "entry/build/default/outputs/default");
const signedHapPath = join(hapOutputsDir, "entry-default-signed.hap");
const unsignedHapPath = join(hapOutputsDir, "entry-default-unsigned.hap");
const LOCK_FILE_NAME = "harmony-build.lock";
const LOCK_POLL_MS = 300;
const STALE_PID_GRACE_MS = 2000;
const STALE_CORRUPT_GRACE_MS = 5000;
const LOCK_WAIT_BUFFER = new Int32Array(new SharedArrayBuffer(4));

function sleepSync(ms) {
  Atomics.wait(LOCK_WAIT_BUFFER, 0, 0, ms);
}

function isProcessAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return error?.code === "EPERM";
  }
}

function readLockState(lockPath) {
  let stat;
  try {
    stat = statSync(lockPath);
  } catch (error) {
    if (error?.code === "ENOENT") return { missing: true };
    throw error;
  }
  const ageMs = Math.max(0, Date.now() - stat.mtimeMs);
  let info = null;
  try {
    info = JSON.parse(readFileSync(lockPath, "utf8"));
  } catch {
    info = null;
  }
  return { missing: false, ageMs, info };
}

export async function withHarmonyBuildLock(
  fn,
  {
    lockDir = targetDir,
    inheritedToken = process.env.HARMONY_BUILD_LOCK_TOKEN || "",
    label = "HarmonyOS 打包",
  } = {},
) {
  mkdirSync(lockDir, { recursive: true });
  const lockPath = join(realpathSync(lockDir), LOCK_FILE_NAME);

  if (inheritedToken) {
    const state = readLockState(lockPath);
    if (!state.missing && state.info?.token === inheritedToken && isProcessAlive(state.info.pid)) {
      return await fn({ lockPath, token: inheritedToken, inherited: true });
    }
  }

  let acquiredToken = "";
  let loggedHolderKey = "";
  while (!acquiredToken) {
    const token = randomUUID();
    try {
      const fd = openSync(lockPath, "wx");
      try {
        const payload = `${JSON.stringify({ pid: process.pid, token, startedAt: new Date().toISOString() })}\n`;
        writeSync(fd, payload, undefined, "utf8");
      } finally {
        closeSync(fd);
      }
      acquiredToken = token;
    } catch (error) {
      if (error?.code !== "EEXIST") throw error;
      const state = readLockState(lockPath);
      if (state.missing) continue;
      const pid = state.info?.pid;
      const stale =
        Number.isInteger(pid) && pid > 0
          ? state.ageMs >= STALE_PID_GRACE_MS && !isProcessAlive(pid)
          : state.ageMs >= STALE_CORRUPT_GRACE_MS;
      if (stale) {
        rmSync(lockPath, { force: true });
        continue;
      }
      const holderKey = `${pid ?? "unknown"}:${state.info?.token ?? ""}`;
      if (holderKey !== loggedHolderKey) {
        loggedHolderKey = holderKey;
        console.log(`[harmony] 等待另一个${label}进程完成（PID ${pid ?? "unknown"}）...`);
      }
      sleepSync(LOCK_POLL_MS);
    }
  }

  try {
    return await fn({ lockPath, token: acquiredToken, inherited: false });
  } finally {
    const current = readLockState(lockPath);
    if (!current.missing && current.info?.token === acquiredToken) {
      rmSync(lockPath, { force: true });
    }
  }
}

function parseArgs(argv) {
  let install = false;
  let skipPrepare = false;
  let target = process.env.HARMONY_TARGET || "";
  let signingProfile = process.env.HARMONY_SIGNING_PROFILE || "";

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--install" || arg === "-i") {
      install = true;
    } else if (arg === "--skip-prepare") {
      skipPrepare = true;
    } else if (arg === "--target" || arg === "-t") {
      target = argv[++i] ?? "";
      if (!target) throw new Error(`${arg} 需要传入设备序列号。`);
    } else if (arg.startsWith("--target=")) {
      target = arg.slice("--target=".length);
    } else if (arg === "--signing-profile") {
      signingProfile = argv[++i] ?? "";
      if (!signingProfile) throw new Error("--signing-profile 需要传入配置文件路径。");
    } else if (arg.startsWith("--signing-profile=")) {
      signingProfile = arg.slice("--signing-profile=".length);
    } else {
      throw new Error(`未知参数: ${arg}`);
    }
  }
  return { install, skipPrepare, target, signingProfile };
}

function firstExisting(candidates) {
  return candidates.find(candidate => candidate && existsSync(candidate));
}

function findInPath(name) {
  const entries = (process.env.PATH || "").split(delimiter).filter(Boolean);
  for (const entry of entries) {
    const candidate = join(entry, name);
    if (existsSync(candidate)) return candidate;
  }
  return undefined;
}

function resolveToolchain() {
  const sdk = firstExisting([
    process.env.DEVECO_SDK_HOME,
    process.env.DEVECO_STUDIO_HOME && join(process.env.DEVECO_STUDIO_HOME, "sdk"),
    windows ? "D:\\Java\\Huawei\\DevEco Studio\\sdk" : undefined,
    windows ? "C:\\Program Files\\Huawei\\DevEco Studio\\sdk" : undefined,
    process.platform === "darwin" ? "/Applications/DevEco-Studio.app/Contents/sdk" : undefined,
  ]);
  if (!sdk) {
    throw new Error("未找到 HarmonyOS SDK，请设置 DEVECO_SDK_HOME 指向 DevEco Studio 的 sdk 目录。");
  }

  const devecoRoot = dirname(sdk);
  const javaHome = firstExisting([
    process.env.JAVA_HOME,
    process.platform === "darwin" ? join(devecoRoot, "jbr/Contents/Home") : join(devecoRoot, "jbr"),
  ]);
  const hvigorJs = firstExisting([
    join(devecoRoot, "tools/hvigor/bin/hvigorw.js"),
    findInPath("hvigorw.js"),
  ]);
  const hvigorBin = hvigorJs
    ? undefined
    : firstExisting([
        join(devecoRoot, "tools/hvigor/bin", windows ? "hvigorw.bat" : "hvigorw"),
        findInPath(windows ? "hvigorw.bat" : "hvigorw"),
      ]);
  if (!hvigorJs && !hvigorBin) {
    throw new Error("未找到 hvigorw，请确认 DevEco Studio 工具链已安装或将其加入 PATH。");
  }

  const hvigorNode = firstExisting([
    join(devecoRoot, "tools/node", windows ? "node.exe" : "bin/node"),
    process.execPath,
  ]);
  const hdc = firstExisting([
    join(sdk, "default/openharmony/toolchains", windows ? "hdc.exe" : "hdc"),
    findInPath(windows ? "hdc.exe" : "hdc"),
  ]);

  const pathAdditions = [
    join(devecoRoot, "tools/node"),
    join(devecoRoot, "tools/ohpm/bin"),
    join(devecoRoot, "tools/hvigor/bin"),
    javaHome && join(javaHome, "bin"),
    hdc && dirname(hdc),
  ].filter(dir => dir && existsSync(dir));

  const env = {
    ...process.env,
    DEVECO_SDK_HOME: sdk,
    ...(javaHome ? { JAVA_HOME: javaHome } : {}),
    PATH: [...pathAdditions, process.env.PATH || ""].filter(Boolean).join(delimiter),
  };

  return { sdk, env, hvigorJs, hvigorBin, hvigorNode, hdc };
}

function run(command, args, options) {
  const result = spawnSync(command, args, { stdio: "inherit", ...options });
  if (result.error) throw result.error;
  if (result.status !== 0) {
    const error = new Error(`${command} exited with status ${result.status ?? 1}.`);
    error.exitCode = result.status ?? 1;
    throw error;
  }
}

function runHvigor(toolchain, env) {
  const args = ["assembleHap", "--mode", "module", "-p", "product=default", "--no-daemon"];
  if (toolchain.hvigorJs) {
    run(toolchain.hvigorNode, [toolchain.hvigorJs, ...args], { cwd: harmonyDir, env });
    return;
  }
  if (windows && /\.(bat|cmd)$/i.test(toolchain.hvigorBin)) {
    run("cmd.exe", ["/d", "/c", toolchain.hvigorBin, ...args], { cwd: harmonyDir, env });
    return;
  }
  run(toolchain.hvigorBin, args, { cwd: harmonyDir, env });
}

function applySigningProfile(explicitPath) {
  const originalRaw = readFileSync(buildProfilePath, "utf8");
  const current = JSON.parse(originalRaw);
  if (Array.isArray(current.app?.signingConfigs) && current.app.signingConfigs.length > 0) {
    return { originalRaw, signed: true, modified: false };
  }

  const candidate = explicitPath
    ? resolve(root, explicitPath)
    : firstExisting([
        join(harmonyDir, "build-profile.local.json5"),
        join(targetDir, "freelove-dev/build-profile.json5"),
      ]);
  if (!candidate) {
    return { originalRaw, signed: false, modified: false };
  }
  if (!existsSync(candidate)) {
    throw new Error(`指定的签名配置文件不存在: ${candidate}`);
  }

  const source = JSON.parse(readFileSync(candidate, "utf8"));
  const signingConfigs = source.app?.signingConfigs;
  if (!Array.isArray(signingConfigs) || signingConfigs.length === 0) {
    if (explicitPath) {
      throw new Error(`签名配置文件缺少有效的 app.signingConfigs: ${candidate}`);
    }
    return { originalRaw, signed: false, modified: false };
  }

  const defaultConfigName =
    source.app?.products?.find(product => product?.signingConfig)?.signingConfig ?? signingConfigs[0].name;
  const merged = {
    ...current,
    app: {
      ...current.app,
      signingConfigs,
      products: (current.app?.products ?? []).map(product =>
        product.signingConfig ? product : { ...product, signingConfig: defaultConfigName },
      ),
    },
  };
  writeFileSync(buildProfilePath, `${JSON.stringify(merged, null, 2)}\n`, "utf8");
  return { originalRaw, signed: true, modified: true };
}

function selectHdcTarget(hdc, env, requested) {
  if (requested) return requested;
  const probe = spawnSync(hdc, ["list", "targets"], { encoding: "utf8", env });
  if (probe.error) throw probe.error;
  if (probe.status !== 0) throw new Error(probe.stderr || "hdc list targets 执行失败。");
  const targets = probe.stdout
    .split(/\r?\n/)
    .map(line => line.trim())
    .filter(line => line && !/^\[?empty\]?$/i.test(line));
  if (targets.length === 0) {
    throw new Error("未检测到已连接的 HarmonyOS 设备（hdc list targets 为空）。");
  }
  if (targets.length > 1) {
    throw new Error(`检测到多台 HarmonyOS 设备（${targets.join(", ")}），请通过 --target <序列号> 指定目标设备。`);
  }
  return targets[0];
}

async function main() {
  const options = parseArgs(process.argv.slice(2));
  const toolchain = resolveToolchain();

  mkdirSync(targetDir, { recursive: true });
  const target = realpathSync(targetDir);

  await withHarmonyBuildLock(
    async ({ token }) => {
      const temp = mkdtempSync(join(target, "harmony-build-"));
      const prepareEnv = {
        ...toolchain.env,
        TEMP: temp,
        TMP: temp,
        HARMONY_BUILD_LOCK_TOKEN: token,
      };

      let signing = { originalRaw: "", signed: false, modified: false };
      try {
        if (!options.skipPrepare) {
          run(process.execPath, [join(root, "scripts/build-harmony-remote.mjs")], {
            cwd: root,
            env: prepareEnv,
          });
        }

        signing = applySigningProfile(options.signingProfile);
        runHvigor(toolchain, toolchain.env);

        const hapPath = signing.signed ? signedHapPath : unsignedHapPath;
        if (!existsSync(hapPath)) {
          throw new Error(`未找到构建产物: ${hapPath}`);
        }
        console.log(`HarmonyOS HAP：${hapPath}`);

        if (options.install) {
          if (!signing.signed) {
            throw new Error(
              "安装到设备需要已签名的 HAP，请设置 HARMONY_SIGNING_PROFILE 或提供 src-harmony/build-profile.local.json5。",
            );
          }
          if (!toolchain.hdc) {
            throw new Error("未找到 hdc 工具，请确认 OpenHarmony SDK toolchains 已安装。");
          }
          const device = selectHdcTarget(toolchain.hdc, toolchain.env, options.target);
          run(toolchain.hdc, ["-t", device, "install", "-r", hapPath], { cwd: root, env: toolchain.env });
        }
      } catch (error) {
        if (typeof error?.exitCode === "number") {
          process.exitCode = error.exitCode;
        } else {
          throw error;
        }
      } finally {
        if (signing.modified) {
          writeFileSync(buildProfilePath, signing.originalRaw, "utf8");
        }
        const resolved = realpathSync(temp);
        if (resolved !== temp || dirname(resolved) !== target) {
          throw new Error(`HarmonyOS 构建临时目录已变化：${temp}`);
        }
        rmSync(resolved, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
      }
    },
    { lockDir: target },
  );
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
  await main();
}
