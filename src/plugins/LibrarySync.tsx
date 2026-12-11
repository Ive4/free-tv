import { useEffect, useId, useState } from "react";
import { Button } from "../components/ui";
import { GlassAccordion, GlassAccordionContent, GlassAccordionItem, GlassAccordionTrigger } from "../components/liquid-glass/glass-accordion";
import { GlassInput } from "../components/liquid-glass/glass-input";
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
  const passwordId = useId();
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

  return <GlassAccordion variant="tiles">
    <GlassAccordionItem value="webdav-library-sync">
      <GlassAccordionTrigger>WebDAV 片库同步</GlassAccordionTrigger>
      <GlassAccordionContent>
        {config?.enabled ? <div className="hpp-header-tools">
          <Button size="sm" disabled={busy} onClick={() => void synchronize()}>{busy ? "正在同步…" : "立即同步"}</Button>
          <Button size="sm" disabled={busy} onClick={() => void configure(false)}>停用同步</Button>
        </div> : config?.configured ? <form className="flex flex-wrap items-center gap-2" onSubmit={event => { event.preventDefault(); void configure(true); }}>
          <label htmlFor={passwordId}>片库同步密码</label>
          <GlassInput id={passwordId} type="password" autoComplete="off" value={password} onValueChange={setPassword}/>
          <Button variant="primary" size="sm" type="submit" disabled={busy || !password}>启用同步</Button>
        </form> : config ? <p>请先在插件配置同步中保存 WebDAV 连接。</p> : null}
        {config?.enabled && <p role="status">{lastSuccessAt ? "上次成功 " + new Date(lastSuccessAt).toLocaleString() : "等待首次同步"}</p>}
        {error && <p role="alert">{error}</p>}
      </GlassAccordionContent>
    </GlassAccordionItem>
  </GlassAccordion>;
}
