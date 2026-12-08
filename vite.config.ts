import { defineConfig, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { readFileSync } from "node:fs";
import { legacyCss } from "./scripts/legacy-css";

const host = process.env.TAURI_DEV_HOST;
const { version } = JSON.parse(
  readFileSync(new URL("./package.json", import.meta.url), "utf8"),
) as { version: string };

const assFiles = new Map([
  ["subtitles-octopus-worker.js", "text/javascript"],
  ["subtitles-octopus-worker-legacy.js", "text/javascript"],
  ["subtitles-octopus-worker.wasm", "application/wasm"],
  ["COPYRIGHT", "text/plain"],
  ["LICENSE", "text/plain"],
]);
const assFile = (name: string) => readFileSync(new URL(
  name === "LICENSE" ? "./node_modules/libass-wasm/LICENSE" : `./node_modules/libass-wasm/dist/js/${name}`,
  import.meta.url,
));
const assAssets: Plugin = {
  name: "ass-assets",
  configureServer(server) {
    server.middlewares.use("/ass", (request, response, next) => {
      const name = request.url?.slice(1).split("?")[0] ?? "";
      const contentType = assFiles.get(name);
      if (!contentType) return next();
      response.setHeader("Content-Type", contentType);
      response.end(assFile(name));
    });
  },
  generateBundle() {
    for (const name of assFiles.keys()) {
      this.emitFile({ type: "asset", fileName: `ass/${name}`, source: assFile(name) });
    }
  },
};

export default defineConfig({
  plugins: [react(), tailwindcss({ optimize: false }), legacyCss(), assAssets],
  clearScreen: false,
  // 版本号只维护 package.json（CI 会按 tag 改写它），界面里的版本由这里注入，避免写死后漂移
  define: {
    __APP_VERSION__: JSON.stringify(version),
  },
  worker: {
    format: "iife",
  },
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    hmr: host ? { protocol: "ws", host, port: 1421 } : undefined,
    watch: { ignored: ["**/src-tauri/**"] },
  },
  envPrefix: ["VITE_", "TAURI_ENV_*"],
  build: {
    target: ["chrome66", "safari14.1"],
    cssTarget: ["chrome66", "safari13"],
    cssCodeSplit: false,
    cssMinify: false,
    minify: "esbuild",
    sourcemap: false,
  },
});
