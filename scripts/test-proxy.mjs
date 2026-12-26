import { spawnSync } from "node:child_process";
import { existsSync, readFileSync, statSync } from "node:fs";
import { dirname, extname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const args = process.argv.slice(2);
const allowedFlags = new Set([
  "--static-only",
  "--rust-only",
  "--browser-only",
  "--skip-docs",
  "--skip-browser",
]);

for (const flag of args) {
  if (!allowedFlags.has(flag)) {
    console.error(`Unknown flag: ${flag}`);
    console.error("Usage: node scripts/test-proxy.mjs [--static-only | --rust-only | --browser-only] [--skip-docs] [--skip-browser]");
    process.exit(2);
  }
}

const staticOnly = args.includes("--static-only");
const rustOnly = args.includes("--rust-only");
const browserOnly = args.includes("--browser-only");
const skipDocs = args.includes("--skip-docs");
const skipBrowser = args.includes("--skip-browser");

const runStatic = !browserOnly;
const runRust = !staticOnly && !browserOnly;
const runBrowser = !staticOnly && !rustOnly && !skipBrowser;

const BINARY_EXTENSIONS = new Set([
  ".png", ".jpg", ".jpeg", ".webp", ".ico", ".icns",
  ".woff", ".woff2", ".ttf", ".otf", ".wasm", ".zip",
  ".pdf", ".mp4", ".dat", ".mmdb", ".bin", ".exe",
  ".dll", ".so", ".dylib",
]);
const MEOW_WORD_RE = /\bmeow\b|meow[-_]/i;
const MEOW_PREFIX_RE = /\bmeow[-_]/i;

const results = [];

function formatMs(ms) {
  return ms >= 1000 ? `${(ms / 1000).toFixed(2)}s` : `${ms}ms`;
}

function defaultStackEnv() {
  const env = { ...process.env };
  delete env.RUST_MIN_STACK;
  return env;
}

function recordStep(stage, name, fn) {
  const started = Date.now();
  console.log(`\n==> [${stage}] ${name}`);
  try {
    fn();
    const elapsedMs = Date.now() - started;
    results.push({ stage, name, ok: true, elapsedMs });
    console.log(`<== PASS [${stage}] ${name} (${formatMs(elapsedMs)})`);
    return true;
  } catch (error) {
    const elapsedMs = Date.now() - started;
    const message = error instanceof Error ? error.message : String(error);
    results.push({ stage, name, ok: false, elapsedMs, message });
    console.error(`<== FAIL [${stage}] ${name} (${formatMs(elapsedMs)}): ${message}`);
    return false;
  }
}

function runCommand(command, commandArgs, options = {}) {
  const printable = [command, ...commandArgs].join(" ");
  console.log(`$ ${printable}`);
  const outcome = spawnSync(command, commandArgs, {
    cwd: root,
    stdio: "inherit",
    env: options.env ?? process.env,
  });
  if (outcome.error) throw outcome.error;
  if (outcome.status !== 0) {
    throw new Error(`Command exited with code ${outcome.status ?? "null"}: ${printable}`);
  }
}

function readText(relPath) {
  return readFileSync(join(root, relPath), "utf8");
}

function verifyStaticInvariants() {
  const concordLicense = join(root, "src-tauri/resources/licenses/concord-GPL-3.0.txt");
  if (!existsSync(concordLicense) || statSync(concordLicense).size <= 1000) {
    throw new Error("Missing or unexpectedly small src-tauri/resources/licenses/concord-GPL-3.0.txt (>1000 bytes required)");
  }

  const oldLicense = join(root, "src-tauri/resources/licenses/meow-rs-MIT.txt");
  if (existsSync(oldLicense)) {
    throw new Error("Old license file src-tauri/resources/licenses/meow-rs-MIT.txt must be removed");
  }

  for (const relPath of ["src-tauri/tauri.conf.json", "src-tauri/tauri.ios.conf.json"]) {
    const content = readText(relPath);
    if (!content.includes("concord-GPL-3.0.txt")) {
      throw new Error(`${relPath} must reference concord-GPL-3.0.txt`);
    }
    if (content.includes("meow-rs-MIT.txt")) {
      throw new Error(`${relPath} must not reference meow-rs-MIT.txt`);
    }
  }

  for (const relPath of [
    "src-tauri/crates/hpp/Cargo.toml",
    "src-tauri/Cargo.toml",
    "src-tauri/crates/remote-harmony/Cargo.toml",
  ]) {
    const content = readText(relPath);
    if (!content.includes("concord")) {
      throw new Error(`${relPath} must reference concord`);
    }
    if (MEOW_PREFIX_RE.test(content)) {
      throw new Error(`${relPath} must not contain legacy meow dependency references`);
    }
  }

  for (const relPath of [
    "scripts/build-windows.mjs",
    "scripts/build-harmony-remote.mjs",
    ".github/workflows/release.yml",
    ".github/workflows/playback.yml",
  ]) {
    const content = readText(relPath);
    if (MEOW_PREFIX_RE.test(content)) {
      throw new Error(`${relPath} must not contain legacy meow references`);
    }
  }

  const listed = spawnSync("git", ["ls-files", "-z"], {
    cwd: root,
    encoding: "utf8",
    maxBuffer: 32 * 1024 * 1024,
  });
  if (listed.error) throw listed.error;
  if (listed.status !== 0) {
    throw new Error(`git ls-files failed with code ${listed.status ?? "null"}`);
  }

  const hits = [];
  for (const relPath of listed.stdout.split("\0")) {
    if (!relPath) continue;
    const normalized = relPath.replaceAll("\\", "/");
    if (normalized.startsWith("docs/superpowers/") || normalized === "scripts/test-proxy.mjs") {
      continue;
    }
    if (BINARY_EXTENSIONS.has(extname(normalized).toLowerCase())) {
      continue;
    }
    const fullPath = join(root, relPath);
    if (!existsSync(fullPath)) continue;
    const lines = readFileSync(fullPath, "utf8").split(/\r?\n/);
    for (let index = 0; index < lines.length; index += 1) {
      if (MEOW_WORD_RE.test(lines[index])) {
        hits.push(`${normalized}:${index + 1}`);
      }
    }
  }
  if (hits.length > 0) {
    throw new Error(`Found unexpected legacy meow references:\n  ${hits.join("\n  ")}`);
  }
}

function printSummary() {
  console.log("\n=== Proxy verification summary ===");
  const stageWidth = Math.max(5, ...results.map(item => item.stage.length));
  const statusWidth = 4;
  for (const item of results) {
    const status = item.ok ? "PASS" : "FAIL";
    console.log(
      `${status.padEnd(statusWidth)} | ${item.stage.padEnd(stageWidth)} | ${formatMs(item.elapsedMs).padStart(7)} | ${item.name}`,
    );
  }
  const failed = results.filter(item => !item.ok);
  console.log(`Total: ${results.length - failed.length}/${results.length} passed`);
  if (failed.length > 0) {
    process.exitCode = 1;
  }
}

const cleanEnv = defaultStackEnv();
const jobs = process.env.PROXY_TEST_JOBS || (process.platform === "win32" ? "1" : "");
const jobsArgs = jobs ? ["-j", jobs] : [];

let ok = true;

if (runStatic) {
  ok = recordStep("static", "Concord license, manifest, and stray-reference invariants", verifyStaticInvariants) && ok;
  if (!skipDocs) {
    ok = recordStep("docs", "Build developer docs", () => {
      runCommand("node", ["scripts/build-docs.mjs"]);
    }) && ok;
    ok = recordStep("docs", "Test developer docs", () => {
      runCommand("node", ["scripts/test-docs.mjs"]);
    }) && ok;
  }
}

if (runRust) {
  const checkTargets = [
    ["hpp default", ["check", "--manifest-path", "src-tauri/crates/hpp/Cargo.toml"]],
    ["hpp builtin-proxy", ["check", "--manifest-path", "src-tauri/crates/hpp/Cargo.toml", "--features", "builtin-proxy"]],
    ["src-tauri", ["check", "--manifest-path", "src-tauri/Cargo.toml"]],
  ];
  let hppBuiltinCheckPassed = false;
  for (const [label, cargoArgs] of checkTargets) {
    const passed = recordStep("cargo-check", label, () => {
      runCommand("cargo", cargoArgs, { env: cleanEnv });
    });
    if (label === "hpp builtin-proxy") hppBuiltinCheckPassed = passed;
    ok = ok && passed;
  }

  if (hppBuiltinCheckPassed) {
    const testTargets = [
      ["lib proxy::", ["--lib", "proxy::"]],
      ["per_plugin_proxy", ["--test", "per_plugin_proxy"]],
      ["builtin_proxy", ["--test", "builtin_proxy"]],
      ["builtin_proxy_import", ["--test", "builtin_proxy_import"]],
      ["builtin_proxy_geo", ["--test", "builtin_proxy_geo"]],
      ["proxy_failover", ["--test", "proxy_failover"]],
      ["streaming_playback multi_node_striping", ["--test", "streaming_playback", "--", "multi_node_striping"]],
    ];
    for (const [label, testArgs] of testTargets) {
      ok = recordStep("cargo-test", label, () => {
        runCommand(
          "cargo",
          [
            "test",
            ...jobsArgs,
            "--manifest-path",
            "src-tauri/crates/hpp/Cargo.toml",
            "--features",
            "builtin-proxy",
            ...testArgs,
          ],
          { env: cleanEnv },
        );
      }) && ok;
    }
  }
}

if (runBrowser) {
  const built = recordStep("browser-e2e", "Build dev_host (--features builtin-proxy)", () => {
    runCommand(
      "cargo",
      [
        "build",
        "--manifest-path",
        "src-tauri/crates/hpp/Cargo.toml",
        "--features",
        "builtin-proxy",
        "--example",
        "dev_host",
      ],
      { env: cleanEnv },
    );
  });
  ok = ok && built;
  if (built) {
    ok = recordStep("browser-e2e", "Run Chromium + Concord proxy E2E", () => {
      runCommand("node", ["scripts/test-plugins.mjs", "--builtin-proxy"], { env: cleanEnv });
    }) && ok;
  }
}

printSummary();
if (!ok) {
  process.exitCode = 1;
}
