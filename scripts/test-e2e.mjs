import { spawn, spawnSync } from "node:child_process";
import { writeFileSync, mkdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");

const UNIT_SUITES = [
  {
    id: "node-tests",
    stage: "unit",
    description: "Node unit tests (category taxonomy, remote intent/voice, search model)",
    args: ["--test", "tests/category-taxonomy.test.mjs", "tests/remote-intent.test.mjs", "tests/remote-voice.test.mjs", "tests/search-model.test.mjs"],
  },
  { id: "media-capabilities", stage: "unit", description: "Media capabilities negotiation & registration", args: ["scripts/test-media-capabilities.mjs"] },
  { id: "playback-state", stage: "unit", description: "Playback session version reload & stale guard", args: ["scripts/test-playback-state.mjs"] },
  { id: "next-episode", stage: "unit", description: "Next-episode preload reuse & cancellation", args: ["scripts/test-next-episode.mjs"] },
  { id: "multilevel-cache", stage: "unit", description: "Multilevel metadata & request cache", args: ["scripts/test-multilevel-cache.mjs"] },
  { id: "recent-session", stage: "unit", description: "Recent playback session persistence", args: ["scripts/test-recent-session.mjs"] },
  { id: "app-updates", stage: "unit", description: "App release update checking", args: ["scripts/test-app-updates.mjs"] },
];

const BROWSER_SUITES = [
  { id: "core", stage: "browser", description: "Core plugin lifecycle, playback, auth, library, social, feed, switch, browsing, resolvers & distribution", args: [] },
  { id: "frontend", stage: "browser", description: "Production UI, search, settings & mobile gestures", args: ["--frontend"] },
  { id: "experience", stage: "browser", description: "Watch experience journey (desktop & mobile)", args: ["--experience"] },
  { id: "builtin-proxy", stage: "browser", description: "Concord built-in proxy, multi-profile, multi-node striping & category dialog", args: ["--builtin-proxy"] },
  { id: "media-acceleration", stage: "browser", description: "Multi-connection progressive/HLS ByteRange/DASH acceleration & toggle", args: ["--media-acceleration"] },
  { id: "plugin-updates", stage: "browser", description: "Shared-manifest dedupe, update toast, deferred install on idle & dismiss", args: ["--plugin-updates"] },
  { id: "downloads", stage: "browser", description: "Offline downloads, pause/resume & HLS/DASH offline playback", args: ["--downloads"] },
  { id: "preferences", stage: "browser", description: "Startup & library preferences", args: ["--preferences"] },
  { id: "source-management", stage: "browser", description: "Source scanning, diagnosis & cleanup", args: ["--source-management"] },
  { id: "collection-import", stage: "browser", description: "Collection import & mutually exclusive IDs", args: ["--collection-import"] },
  { id: "import-auto", stage: "browser", description: "Auto-detect import (Miru/TVBox/HPP)", args: ["--import-auto"] },
  { id: "downgrade-import", stage: "browser", description: "Plugin downgrade import protection", args: ["--downgrade-import"] },
  { id: "m3u-import", stage: "browser", description: "M3U playlist import & playback", args: ["--m3u-import"] },
  { id: "open-media", stage: "browser", description: "Open external media (MP4/HLS/DASH)", args: ["--open-media"] },
  { id: "torrent-playback", stage: "browser", description: "In-app BitTorrent streaming playback", args: ["--torrent-playback"] },
  { id: "external-audio", stage: "browser", description: "External audio track playback & headers", args: ["--external-audio"] },
  { id: "ass-subtitles", stage: "browser", description: "ASS/SSA subtitle rendering", args: ["--ass-subtitles"] },
  { id: "external-playback", stage: "browser", description: "External player handoff", args: ["--external-playback"] },
  { id: "type-category", stage: "browser", description: "Type category browsing view", args: ["--type-category"] },
  { id: "aggregate-search", stage: "browser", description: "Aggregate multi-plugin search", args: ["--aggregate-search"] },
  { id: "plugin-sync", stage: "browser", description: "Plugin configuration sync", args: ["--plugin-sync"] },
  { id: "library-sync", stage: "browser", description: "Two-host WebDAV library sync", args: ["--library-sync"] },
  { id: "android-tv", stage: "browser", description: "Android TV focus audit & remote actions", args: ["--android-tv"] },
  { id: "phone-remote", stage: "browser", description: "Phone remote control UI", args: ["--phone-remote"] },
  { id: "desktop-remote-navigation", stage: "browser", description: "Desktop remote navigation", args: ["--desktop-remote-navigation"] },
  { id: "playback-handoff-tv", stage: "browser", description: "Phone-to-TV playback handoff (TV side)", args: ["--playback-handoff-tv"] },
  { id: "playback-handoff-phone", stage: "browser", description: "Phone-to-TV playback handoff (phone side)", args: ["--playback-handoff-phone"] },
];

const ALL_SUITES = [...UNIT_SUITES, ...BROWSER_SUITES];

function printUsage() {
  console.log(`Usage: node scripts/test-e2e.mjs [options]

Options:
  --list               List all registered E2E suites and exit
  --only <a,b>         Run only matching suite IDs (comma-separated)
  --suite <name>       Add a single suite ID to run (repeatable)
  --skip <a,b>         Skip matching suite IDs (comma-separated)
  --unit-only          Run only Node unit/contract suites
  --browser-only       Run only browser E2E suites
  --skip-build         Reuse existing dev_host binary
  --fail-fast          Stop launching remaining suites after first failure
  --concurrency <N>    Browser suite concurrency (default: 1, max: 4)
  --json <path>        Write JSON summary report to <path>
  --help               Show this help`);
}

function parseArgs(argv) {
  const opts = {
    list: false,
    only: new Set(),
    skip: new Set(),
    unitOnly: false,
    browserOnly: false,
    skipBuild: false,
    failFast: false,
    concurrency: 1,
    jsonPath: null,
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--help" || arg === "-h") {
      printUsage();
      process.exit(0);
    } else if (arg === "--list") {
      opts.list = true;
    } else if (arg === "--unit-only") {
      opts.unitOnly = true;
    } else if (arg === "--browser-only") {
      opts.browserOnly = true;
    } else if (arg === "--skip-build") {
      opts.skipBuild = true;
    } else if (arg === "--fail-fast") {
      opts.failFast = true;
    } else if (arg === "--only") {
      const value = argv[++i];
      if (!value) throw new Error("--only requires a value");
      for (const id of value.split(",").map(s => s.trim()).filter(Boolean)) opts.only.add(id);
    } else if (arg === "--suite") {
      const value = argv[++i];
      if (!value) throw new Error("--suite requires a value");
      opts.only.add(value.trim());
    } else if (arg === "--skip") {
      const value = argv[++i];
      if (!value) throw new Error("--skip requires a value");
      for (const id of value.split(",").map(s => s.trim()).filter(Boolean)) opts.skip.add(id);
    } else if (arg === "--concurrency") {
      const value = Number(argv[++i]);
      if (!Number.isInteger(value) || value < 1 || value > 4) {
        throw new Error("--concurrency must be an integer between 1 and 4");
      }
      opts.concurrency = value;
    } else if (arg === "--json") {
      const value = argv[++i];
      if (!value) throw new Error("--json requires a file path");
      opts.jsonPath = value;
    } else {
      throw new Error(`Unknown flag: ${arg}`);
    }
  }
  if (opts.unitOnly && opts.browserOnly) {
    throw new Error("--unit-only and --browser-only are mutually exclusive");
  }
  return opts;
}

function cleanEnv() {
  const env = { ...process.env };
  delete env.RUST_MIN_STACK;
  return env;
}

function formatMs(ms) {
  return ms >= 1000 ? `${(ms / 1000).toFixed(2)}s` : `${ms}ms`;
}

function runNodeSuite(suite, env, bufferOutput) {
  const cmdArgs = suite.stage === "unit" ? suite.args : ["scripts/test-plugins.mjs", ...suite.args];
  const started = Date.now();
  return new Promise(resolvePromise => {
    let stdout = "";
    let stderr = "";
    const child = spawn(process.execPath, cmdArgs, {
      cwd: root,
      env,
      stdio: bufferOutput ? ["ignore", "pipe", "pipe"] : "inherit",
    });
    if (bufferOutput) {
      child.stdout.on("data", chunk => { stdout += chunk; });
      child.stderr.on("data", chunk => { stderr += chunk; });
    }
    child.on("error", err => {
      resolvePromise({
        id: suite.id,
        stage: suite.stage,
        ok: false,
        elapsedMs: Date.now() - started,
        error: err.message,
        output: stdout + stderr,
      });
    });
    child.on("close", code => {
      resolvePromise({
        id: suite.id,
        stage: suite.stage,
        ok: code === 0,
        exitCode: code,
        elapsedMs: Date.now() - started,
        output: stdout + stderr,
      });
    });
  });
}

async function runPool(suites, concurrency, env, failFast, results) {
  const bufferOutput = concurrency > 1;
  let nextIndex = 0;
  let aborted = false;

  const worker = async () => {
    while (!aborted) {
      const idx = nextIndex++;
      if (idx >= suites.length) return;
      const suite = suites[idx];
      console.log(`\n==> [${suite.stage}] ${suite.id}`);
      const res = await runNodeSuite(suite, env, bufferOutput);
      results.push(res);
      if (res.ok) {
        console.log(`<== PASS [${res.stage}] ${res.id} (${formatMs(res.elapsedMs)})`);
      } else {
        console.error(`<== FAIL [${res.stage}] ${res.id} (${formatMs(res.elapsedMs)}) exit=${res.exitCode ?? "err"}`);
        if (bufferOutput && res.output) {
          console.error(res.output.slice(-6000));
        }
        if (failFast) aborted = true;
      }
    }
  };

  await Promise.all(Array.from({ length: Math.min(concurrency, suites.length) }, () => worker()));
}

function buildDevHost(env) {
  const started = Date.now();
  const jobs = process.env.E2E_BUILD_JOBS || (process.platform === "win32" ? "2" : "");
  const cargoArgs = [
    "build",
    "--manifest-path",
    "src-tauri/crates/hpp/Cargo.toml",
    "--features",
    "builtin-proxy",
    "--example",
    "dev_host",
    ...(jobs ? ["-j", jobs] : []),
  ];
  console.log(`\n==> [build] cargo ${cargoArgs.join(" ")}`);
  const outcome = spawnSync("cargo", cargoArgs, {
    cwd: root,
    env,
    stdio: "inherit",
  });
  const elapsedMs = Date.now() - started;
  if (outcome.error) {
    return { id: "dev_host", stage: "build", ok: false, elapsedMs, error: outcome.error.message };
  }
  if (outcome.status !== 0) {
    return { id: "dev_host", stage: "build", ok: false, elapsedMs, exitCode: outcome.status };
  }
  console.log(`<== PASS [build] dev_host (${formatMs(elapsedMs)})`);
  return { id: "dev_host", stage: "build", ok: true, elapsedMs };
}

function printSummary(results) {
  console.log("\n=== FreeTV E2E summary ===");
  const stageWidth = Math.max(5, ...results.map(r => r.stage.length));
  const idWidth = Math.max(10, ...results.map(r => r.id.length));
  for (const r of results) {
    const status = r.ok ? "PASS" : "FAIL";
    console.log(`${status} | ${r.stage.padEnd(stageWidth)} | ${formatMs(r.elapsedMs).padStart(8)} | ${r.id.padEnd(idWidth)}`);
  }
  const passed = results.filter(r => r.ok).length;
  const failed = results.length - passed;
  const totalMs = results.reduce((acc, r) => acc + r.elapsedMs, 0);
  console.log(`Total: ${passed}/${results.length} passed, ${failed} failed (${formatMs(totalMs)})`);
}

let opts;
try {
  opts = parseArgs(process.argv.slice(2));
} catch (error) {
  console.error(error.message);
  printUsage();
  process.exit(2);
}

if (opts.list) {
  for (const s of ALL_SUITES) {
    console.log(`${s.stage.padEnd(7)}  ${s.id.padEnd(28)}  ${s.description}`);
  }
  process.exit(0);
}

const knownIds = new Set(ALL_SUITES.map(s => s.id));
for (const id of [...opts.only, ...opts.skip]) {
  if (!knownIds.has(id)) {
    console.error(`Unknown suite id: ${id}`);
    process.exit(2);
  }
}

const selected = ALL_SUITES.filter(suite => {
  if (opts.unitOnly && suite.stage !== "unit") return false;
  if (opts.browserOnly && suite.stage !== "browser") return false;
  if (opts.only.size > 0 && !opts.only.has(suite.id)) return false;
  if (opts.skip.has(suite.id)) return false;
  return true;
});

if (selected.length === 0) {
  console.error("No suites selected.");
  process.exit(2);
}

const unitSelected = selected.filter(s => s.stage === "unit");
const browserSelected = selected.filter(s => s.stage === "browser");
const env = cleanEnv();
const results = [];

const run = async () => {
  if (unitSelected.length > 0) {
    await runPool(unitSelected, 1, env, opts.failFast, results);
    if (opts.failFast && results.some(r => !r.ok)) return;
  }

  if (browserSelected.length > 0 && !opts.skipBuild) {
    const buildResult = buildDevHost(env);
    results.push(buildResult);
    if (!buildResult.ok) return;
  }

  if (browserSelected.length > 0) {
    await runPool(browserSelected, opts.concurrency, env, opts.failFast, results);
  }
};

await run();
printSummary(results);

if (opts.jsonPath) {
  const fullPath = resolve(root, opts.jsonPath);
  mkdirSync(dirname(fullPath), { recursive: true });
  writeFileSync(fullPath, JSON.stringify({
    timestamp: new Date().toISOString(),
    results: results.map(({ output: _output, ...rest }) => rest),
    passed: results.filter(r => r.ok).length,
    failed: results.filter(r => !r.ok).length,
  }, null, 2));
  console.log(`JSON report saved: ${fullPath}`);
}

if (results.some(r => !r.ok)) {
  process.exitCode = 1;
}
