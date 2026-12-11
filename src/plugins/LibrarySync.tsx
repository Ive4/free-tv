import { useEffect, useId, useState } from "react";
import { Button, Panel } from "../components/ui";
import { GlassInput } from "../components/liquid-glass/glass-input";
import { FREETV_INPUT_OPTICS, useGlassPreferences } from "../components/liquidGlassSupport";
import { IChevronDown, IRefresh } from "../icons";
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

export function useLibrarySync(active: boolean) {
  const passwordId = useId();
  const panelId = useId();
  const [open, setOpen] = useState(false);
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

  return {
    passwordId,
    panelId,
    open,
    setOpen,
    config,
    password,
    setPassword,
    lastSuccessAt,
    error,
    busy,
    configure,
    synchronize,
  };
}

export type LibrarySyncState = ReturnType<typeof useLibrarySync>;

export function LibrarySyncTrigger({ sync }: { sync: LibrarySyncState }) {
  const state = sync.error ? "error" : sync.config?.enabled ? "on" : "idle";
  return (
    <Button
      className="library-sync-trigger"
      aria-expanded={sync.open}
      aria-controls={sync.panelId}
      onClick={() => sync.setOpen(v => !v)}
    >
      <span className="library-sync-dot" data-state={state} aria-hidden="true" />
      <span>WebDAV 片库同步</span>
      <IChevronDown size={14} className="library-sync-chevron" />
    </Button>
  );
}

export function LibrarySyncPanel({ sync }: { sync: LibrarySyncState }) {
  const { theme } = useGlassPreferences();
  if (!sync.open) return null;
  const state = sync.error ? "error" : sync.config?.enabled ? "on" : "idle";

  return (
    <Panel as="section" id={sync.panelId} className="library-sync-panel" aria-label="WebDAV 片库同步">
      {sync.config?.enabled ? (
        <div className="library-sync-row">
          <p className="library-sync-status" role="status">
            <span className="library-sync-dot" data-state={state} aria-hidden="true" />
            <span>{sync.lastSuccessAt ? "上次成功 " + new Date(sync.lastSuccessAt).toLocaleString() : "等待首次同步"}</span>
          </p>
          <div className="library-sync-actions">
            <Button variant="primary" size="sm" disabled={sync.busy} onClick={() => void sync.synchronize()}>
              <IRefresh size={14} />{sync.busy ? "正在同步…" : "立即同步"}
            </Button>
            <Button size="sm" disabled={sync.busy} onClick={() => void sync.configure(false)}>停用同步</Button>
          </div>
        </div>
      ) : sync.config?.configured ? (
        <form className="library-sync-form" onSubmit={event => { event.preventDefault(); void sync.configure(true); }}>
          <label htmlFor={sync.passwordId}>片库同步密码</label>
          <GlassInput
            size="sm"
            data-theme={theme}
            className="library-sync-input max-w-full"
            id={sync.passwordId}
            type="password"
            autoComplete="off"
            clearLabel="清空密码"
            placeholder="输入备份密码…"
            value={sync.password}
            onValueChange={sync.setPassword}
            blur={6}
            tint={theme === "dark" ? 0.62 : 0.82}
            optics={FREETV_INPUT_OPTICS}
          />
          <Button variant="primary" size="sm" type="submit" disabled={sync.busy || !sync.password}>启用同步</Button>
        </form>
      ) : sync.config ? (
        <p className="library-sync-hint">请先在插件配置同步中保存 WebDAV 连接。</p>
      ) : null}
      {sync.error && <p className="library-sync-error" role="alert">{sync.error}</p>}
    </Panel>
  );
}
