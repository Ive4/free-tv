import { useEffect, useState } from "react";
import { pluginCommand, pluginError } from "./client";

export const librarySyncEvent = "hpp.library.sync.result";
export type LibrarySyncUpdate = { lastSuccessAt: number } | { error: string };
type SyncConfig = { configured: boolean; enabled: boolean };

let pending: Promise<void> | undefined;
export function syncLibrary(automatic: boolean) {
  if (!pending) {
    pending = pluginCommand<{ lastSuccessAt: number } | null>("library.sync.run", { direction: "merge", automatic })
      .then(
        report => {
          if (report) window.dispatchEvent(new CustomEvent<LibrarySyncUpdate>(librarySyncEvent, { detail: report }));
        },
        error => {
          window.dispatchEvent(new CustomEvent<LibrarySyncUpdate>(librarySyncEvent, { detail: { error: pluginError(error) } }));
        },
      ).finally(() => { pending = undefined; });
  }
  return pending;
}

export default function LibrarySyncControls({ active }: { active: boolean }) {
  const [config, setConfig] = useState<SyncConfig>();
  const [password, setPassword] = useState("");
  const [lastSuccessAt, setLastSuccessAt] = useState<number | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    if (!active) return;
    let live = true;
    const updated = (event: Event) => {
      const result = (event as CustomEvent<LibrarySyncUpdate>).detail;
      if ("error" in result) setError(result.error);
      else {
        setLastSuccessAt(result.lastSuccessAt);
        setError("");
      }
    };
    window.addEventListener(librarySyncEvent, updated);
    void Promise.all([
      pluginCommand<SyncConfig>("library.sync.config"),
      pluginCommand<{ lastSuccessAt: number | null }>("library.sync.status"),
    ]).then(([settings, status]) => {
      if (!live) return;
      setConfig(settings);
      setLastSuccessAt(status.lastSuccessAt);
      if (settings.enabled && navigator.onLine) void syncLibrary(true);
    }, cause => { if (live) setError(pluginError(cause)); });
    return () => { live = false; window.removeEventListener(librarySyncEvent, updated); };
  }, [active]);

  async function configure(enabled: boolean) {
    setError("");
    setBusy(true);
    try {
      const result = await pluginCommand<SyncConfig>("library.sync.enable", { enabled, backupPassword: password });
      setConfig(result);
      setPassword("");
      if (result.enabled && navigator.onLine) await syncLibrary(false);
    } catch (cause) {
      setError(pluginError(cause));
    } finally {
      setBusy(false);
    }
  }
  async function synchronize() {
    setError("");
    setBusy(true);
    await syncLibrary(false);
    setBusy(false);
  }

  return <details>
    <summary>WebDAV 片库同步</summary>
    {config?.enabled ? <div className="hpp-header-tools">
      <button disabled={busy} onClick={() => void synchronize()}>{busy ? "正在同步…" : "立即同步"}</button>
      <button disabled={busy} onClick={() => void configure(false)}>停用同步</button>
    </div> : config?.configured ? <form onSubmit={event => { event.preventDefault(); void configure(true); }}>
      <label>片库同步密码<input type="password" autoComplete="off" value={password} onChange={event => setPassword(event.target.value)}/></label>
      <button type="submit" disabled={busy || !password}>启用同步</button>
    </form> : config ? <p>请先在插件配置同步中保存 WebDAV 连接。</p> : null}
    {config?.enabled && <p role="status">{lastSuccessAt ? "上次成功 " + new Date(lastSuccessAt).toLocaleString() : "等待首次同步"}</p>}
    {error && <p role="alert">{error}</p>}
  </details>;
}
