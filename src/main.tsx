import "./legacyRuntime";
import "./index.css";
import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import CacheSettings from "./plugins/CacheSettings";
import { AppProvider } from "./store";
import { invoke } from "@tauri-apps/api/core";
import { GlassStyles } from "./components/liquid-glass/glass-layer";
import { useSyncGlassGlobals } from "./components/liquidGlassSupport";


/* 运行期错误统一落到 debug.log，便于自查 */
function report(kind: string, msg: string) {
  invoke("debug_log", { msg: `[${kind}] ${msg}` }).catch(() => {});
}
window.addEventListener("error", (e) => {
  report("error", `${e.message} @ ${e.filename}:${e.lineno}:${e.colno}`);
});
window.addEventListener("unhandledrejection", (e) => {
  report("reject", String((e.reason && (e.reason.stack || e.reason.message)) || e.reason));
});
if (typeof window !== "undefined" && "__TAURI_INTERNALS__" in window) {
  let lastTick = performance.now();
  let lastReport = 0;
  window.setInterval(() => {
    const now = performance.now();
    const blockedMs = Math.round(now - lastTick - 1000);
    lastTick = now;
    if (document.visibilityState === "visible" && blockedMs >= 2500 && now - lastReport >= 10_000) {
      lastReport = now;
      report("ui:stall", `main_thread_blocked_ms=${blockedMs}`);
    }
  }, 1000);
}

const view = new URLSearchParams(window.location.search);
const cacheWindow = view.get("view") === "cache-settings";
if (cacheWindow) {
  const theme = view.get("theme") === "light" ? "light" : "dark";
  document.documentElement.classList.toggle("theme-light", theme === "light");
  document.documentElement.classList.toggle("dark", theme === "dark");
  document.documentElement.dataset.theme = theme;
  document.documentElement.style.colorScheme = theme;
}

function CacheWindowRoot() {
  useSyncGlassGlobals();
  return <><GlassStyles/><CacheSettings/></>;
}

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    {cacheWindow ? <CacheWindowRoot/> : <AppProvider>
      <App />
    </AppProvider>}
  </React.StrictMode>,
);
