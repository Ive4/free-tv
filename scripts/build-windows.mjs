import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, renameSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import AdmZip from "adm-zip";

const require = createRequire(import.meta.url);
const tauri = require.resolve("@tauri-apps/cli/tauri.js");
const root = fileURLToPath(new URL("../", import.meta.url));
const tauriDir = join(root, "src-tauri");
const targetDir = resolve(tauriDir, process.env.CARGO_TARGET_DIR || "target");
mkdirSync(targetDir, { recursive: true });
const target = realpathSync(targetDir);
const temp = mkdtempSync(join(target, "win-build-"));
const toolchain = "x86_64-pc-windows-msvc";
const rustVersion = process.env.FREE_TV_BUILD_RUST_VERSION || "stable";
const args = process.argv.slice(2);

try {
  const result = spawnSync("rustup", [
    "run", `${rustVersion}-${toolchain}`, process.execPath, tauri,
    "build", "--bundles", "nsis", "--target", toolchain,
    ...args,
  ], {
    cwd: root,
    env: { ...process.env, TEMP: temp, TMP: temp },
    stdio: "inherit",
  });
  if (result.error) throw result.error;
  process.exitCode = result.status ?? 1;
  if (result.status === 0 && args.length === 0) {
    const { mainBinaryName, version } = JSON.parse(readFileSync(join(tauriDir, "tauri.conf.json"), "utf8"));
    const release = join(target, toolchain, "release");
    const portable = join(release, "bundle", "portable");
    const filename = `${mainBinaryName}_${version}_x64_portable.zip`;
    const stagedArchive = join(temp, filename);
    const zip = new AdmZip();
    zip.addLocalFile(join(release, `${mainBinaryName}.exe`));
    zip.addLocalFile(join(tauriDir, "resources", "licenses", "concord-GPL-3.0.txt"), "licenses");
    zip.writeZip(stagedArchive);
    mkdirSync(portable, { recursive: true });
    const archive = join(portable, filename);
    renameSync(stagedArchive, archive);
    console.log(`免安装包：${archive}`);
  }
} finally {
  const resolved = realpathSync(temp);
  if (resolved !== temp || dirname(resolved) !== target) {
    throw new Error(`Windows 打包临时目录已变化：${temp}`);
  }
  rmSync(resolved, { recursive: true });
}
