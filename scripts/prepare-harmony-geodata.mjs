import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { gunzipSync } from "node:zlib";

const destination = fileURLToPath(new URL("../src-harmony/entry/src/main/resources/rawfile/proxy-geodata/", import.meta.url));
const dbip = "https://download.db-ip.com/free";
const meta = "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat";
const geoSiteRevision = "993893eadac30eff36f70c6f63951d02c2c1028a";
const assets = [
  ["Country.mmdb", `${dbip}/dbip-country-lite-2026-12.mmdb.gz`, "83d74f5ddede7aa8a842e4025318f5428e06db969593a9210b92c80b17c09c1d"],
  ["ASN.mmdb", `${dbip}/dbip-asn-lite-2026-12.mmdb.gz`, "c9d3c3f57a9dc394e754094f5ff8d596857066efd4a5a862afe817bc97b98f66"],
  ["geosite.dat", `${meta}/${geoSiteRevision}/geosite.dat`, "4ab2867e09489701a07be9c6626bf6035c8bd36d7638c07f27ffadcee39d5c96"],
  ["LICENSE-MetaCubeX.txt", `${meta}/master/LICENSE`, "3972dc9744f6499f0f9b2dbf76696f2ae7ad8af9b23dde66d6af86c9dfb36986"],
];

export function prepareHarmonyGeoData() {
  mkdirSync(destination, { recursive: true });
  const sha256 = data => createHash("sha256").update(data).digest("hex");
  for (const [name, url, digest] of assets) {
    const file = join(destination, name);
    if (existsSync(file) && sha256(readFileSync(file)) === digest) continue;
    const result = spawnSync("curl", ["--fail", "--location", "--silent", "--show-error", "--retry", "2",
      "--connect-timeout", "20", "--max-time", "120", url], {
      maxBuffer: 32 * 1024 * 1024,
      stdio: ["ignore", "pipe", "inherit"],
    });
    if (result.error) throw result.error;
    if (result.status !== 0) throw new Error(`Failed to download ${url}`);
    const data = url.endsWith(".gz") ? gunzipSync(result.stdout) : result.stdout;
    if (sha256(data) !== digest) throw new Error(`SHA-256 mismatch for ${url}`);
    const temporary = `${file}.${process.pid}.partial`;
    try {
      writeFileSync(temporary, data);
      renameSync(temporary, file);
    } finally {
      rmSync(temporary, { force: true });
    }
  }
  writeFileSync(join(destination, "NOTICE.txt"), [
    "Country.mmdb and ASN.mmdb contain DB-IP Lite data for December 2026.",
    "IP Geolocation by DB-IP (https://db-ip.com), licensed under CC BY 4.0",
    "(https://creativecommons.org/licenses/by/4.0/). The database files were decompressed and renamed.",
    `geosite.dat is distributed by MetaCubeX (https://github.com/MetaCubeX/meta-rules-dat/tree/${geoSiteRevision}) under the license in LICENSE-MetaCubeX.txt.`,
    "GeoSite source and build scripts: https://github.com/MetaCubeX/meta-rules-dat",
    "",
  ].join("\n"));
}
