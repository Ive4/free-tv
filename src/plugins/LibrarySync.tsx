import { useEffect, useId, useState } from "react";
import { Button } from "../components/ui";
import { InlineLoading } from "../components/LoadingStatus";
import { GlassInput } from "../components/liquid-glass/glass-input";
import { FREETV_INPUT_OPTICS, useGlassPreferences } from "../components/liquidGlassSupport";
import { IChevR, IRefresh } from "../icons";
import { pluginCommand, pluginError } from "./client";
import { Setting } from "./Setting";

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

export function useAutoLibrarySync(active: boolean) {
  useEffect(() => {
    if (!active) return;
    let live = true;
    void pluginCommand<SyncConfig>("library.sync.config").then(settings => {
      if (live && settings.enabled && navigator.onLine) void syncLibrary(true);
    }, () => {});
    return () => { live = false; };
  }, [active]);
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

export function LibrarySyncSetting({ active }: { active: boolean }) {
  const { theme } = useGlassPreferences();
  const sync = useLibrarySync(active);
  const state = sync.error ? "error" : sync.config?.enabled ? "on" : "idle";
  const summary = sync.error
    ? "同步遇到错误"
    : sync.config?.enabled
      ? sync.lastSuccessAt
        ? "已启用 · 上次成功 " + new Date(sync.lastSuccessAt).toLocaleString()
        : "已启用 · 等待首次同步"
      : sync.config?.configured
        ? "已保存 WebDAV 连接，点击输入密码启用"
        : sync.config
          ? "需先在插件配置同步中保存 WebDAV 连接"
          : "通过 WebDAV 在设备间同步观看记录与收藏";

  return (
    <div className="library-sync-setting">
      <button
        type="button"
        className="settings-entry library-sync-entry"
        aria-expanded={sync.open}
        aria-controls={sync.panelId}
        onClick={() => sync.setOpen(v => !v)}
      >
        <Setting icon={<IRefresh size={16}/>} title="WebDAV 片库同步" description={summary}>
          <span className="inline-flex items-center gap-2">
            <span className="library-sync-dot" data-state={state} aria-hidden="true" />
            <IChevR size={16} className="settings-disclosure-arrow"/>
          </span>
        </Setting>
      </button>
      {sync.open && (
        <section id={sync.panelId} className="library-sync-panel" aria-label="WebDAV 片库同步">
          {sync.config?.enabled ? (
            <div className="library-sync-row">
              <p className="library-sync-status" role="status">
                <span className="library-sync-dot" data-state={state} aria-hidden="true" />
                <span>{sync.lastSuccessAt ? "上次成功 " + new Date(sync.lastSuccessAt).toLocaleString() : "等待首次同步"}</span>
              </p>
              <div className="library-sync-actions">
                <Button className="settings-action" variant="primary" size="sm" loading={sync.busy} onClick={() => void sync.synchronize()}>
                  {!sync.busy && <IRefresh size={14} />}{sync.busy ? "正在同步…" : "立即同步"}
                </Button>
                <Button className="settings-action" size="sm" disabled={sync.busy} onClick={() => void sync.configure(false)}>停用同步</Button>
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
              <Button className="settings-action" variant="primary" size="sm" type="submit" loading={sync.busy} disabled={!sync.password}>启用同步</Button>
            </form>
          ) : sync.config ? (
            <p className="library-sync-hint">请先在插件配置同步中保存 WebDAV 连接。</p>
          ) : !sync.error ? <InlineLoading>正在读取同步设置…</InlineLoading> : null}
          {sync.error && <p className="library-sync-error" role="alert">{sync.error}</p>}
        </section>
      )}
    </div>
  );
}
