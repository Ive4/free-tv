import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Button, IconButton, Panel } from "../components/ui";
import { IBack, ICache, IChevR, IClose } from "../icons";
import { registerBackHandler } from "../back";
import { pluginError } from "./client";
import { notifyContentCacheCleared } from "./metadataCache";
import { Setting } from "./Setting";
import { GlassCard } from "../components/liquid-glass/glass-card";
import { GlassInput } from "../components/liquid-glass/glass-input";
import { FREETV_DIALOG_OPTICS, useGlassPreferences } from "../components/liquidGlassSupport";
import "./cache-settings.css";

const cacheKinds = [
  { id: "images", label: "图片缓存" },
  { id: "video", label: "视频数据缓存" },
] as const;

type Kind = typeof cacheKinds[number]["id"];
type HostCache = Record<Kind, { limitMb: number; usedBytes: number }> & {
  plugins: { usedBytes: number };
  content: { usedBytes: number };
  http: { usedBytes: number };
  subtitles: { usedBytes: number };
  downloads: { usedBytes: number };
};
type ModelCache = { usedBytes: number; busy: boolean };
type CacheState = HostCache & { model: ModelCache | { error: string } };

async function cacheCommand(action: "state" | "set" | "clear", params: Record<string, unknown> = {}, clearModel = false): Promise<CacheState> {
  const [cache, model] = await Promise.allSettled([
    invoke<HostCache>("hpp_manage", { action: `cache.${action}`, params }),
    invoke<ModelCache>("model_cache", { clear: clearModel }),
  ]);
  if (cache.status === "rejected") throw cache.reason;
  if (action === "clear" && params.kind === "content") notifyContentCacheCleared();
  if (action === "clear" && params.kind === "images") window.dispatchEvent(new Event("hpp.cache.images.cleared"));
  if (clearModel && model.status === "rejected") throw model.reason;
  return { ...cache.value, model: model.status === "fulfilled" ? model.value : { error: pluginError(model.reason) } };
}

const mb = new Intl.NumberFormat("zh-CN", { maximumFractionDigits: 1 });
function usage(bytes: number) {
  return bytes > 0 && bytes < 1024 * 1024 / 10 ? "< 0.1" : mb.format(bytes / (1024 * 1024));
}

export function CacheSettingsEntry() {
  const [open, setOpen] = useState(false);
  const close = useCallback(() => setOpen(false), []);
  return <>
    <button type="button" className="settings-entry" aria-label="打开缓存设置" aria-haspopup="dialog" onClick={() => setOpen(true)}>
      <Setting icon={<ICache size={16}/>} title="缓存设置" description="查看占用与清理缓存"><IChevR size={16}/></Setting>
    </button>
    {open && <CacheSettingsDialog onClose={close}/>}
  </>;
}

function CacheSettingsDialog({ onClose }: { onClose: () => void }) {
  const { theme } = useGlassPreferences();
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const dialog = ref.current!;
    const opener = document.activeElement;
    dialog.showModal();
    const unregister = registerBackHandler(() => { onClose(); return true; });
    return () => {
      unregister();
      dialog.close();
      if (opener instanceof HTMLElement) opener.focus({ preventScroll: true });
    };
  }, [onClose]);
  return <dialog ref={ref} className="hg-settings-dialog hg-cache-dialog" aria-labelledby="cache-settings-title"
    onCancel={event => { event.preventDefault(); onClose(); }}
    onClick={event => { if (event.target === event.currentTarget) onClose(); }}>
    <GlassCard as="div" blur={12} tint={theme === "dark" ? 0.8 : 0.9} optics={FREETV_DIALOG_OPTICS} className="hg-dialog-glass-frame hg-cache-frame">
      <div className="hg-dialog-scroll hg-cache-scroll">
        <CacheSettings onClose={onClose}/>
      </div>
    </GlassCard>
  </dialog>;
}

type CacheSettingsProps = { onBack?: () => void; onClose?: never } | { onBack?: never; onClose: () => void };

export default function CacheSettings({ onBack, onClose }: CacheSettingsProps) {
  const [state, setState] = useState<CacheState | null>(null);
  const [draft, setDraft] = useState<Partial<Record<Kind, string>>>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [message, setMessage] = useState("");

  async function run(command: () => Promise<CacheState>, success = "") {
    setBusy(true);
    setError("");
    setMessage("");
    try {
      setState(await command());
      setMessage(success);
    } catch (failure) {
      setError(pluginError(failure));
    } finally {
      setBusy(false);
    }
  }

  useEffect(() => {
    let active = true;
    void cacheCommand("state").then(value => {
      if (active) setState(value);
    }, failure => {
      if (active) setError(pluginError(failure));
    });
    return () => { active = false; };
  }, []);

  return <section className={`cache-settings ${onBack ? "cache-settings-page" : ""}`} aria-labelledby="cache-settings-title">
    <header>
      {onBack && <button type="button" className="hg-back-button" onClick={onBack} aria-label="返回设置"><IBack size={20}/></button>}
      <h1 id="cache-settings-title">缓存设置</h1>
      {onClose && <IconButton onClick={onClose} aria-label="关闭缓存设置"><IClose size={20}/></IconButton>}
    </header>
    {state ? <>
      <div className="cache-settings-summary">
        <span>计入额度 {usage(state.images.usedBytes + state.video.usedBytes + state.subtitles.usedBytes + state.plugins.usedBytes + state.content.usedBytes)} MB</span>
        <Button disabled={busy} onClick={() => void run(() => cacheCommand("state"))}>刷新</Button>
      </div>
      <Panel as="div" className="cache-settings-list">
        {cacheKinds.map(({ id, label }) => {
          const value = state[id];
          const input = draft[id] ?? String(value.limitMb);
          return <form key={id} className="cache-settings-row" onSubmit={event => {
            event.preventDefault();
            const limitMb = Number(input);
            if (limitMb === value.limitMb || busy) return;
            void run(() => cacheCommand("set", { kind: id, limitMb }), `${label}上限已保存`);
          }}>
            <div>
              <h2>{label}</h2>
              <p>{value.limitMb === 0 ? "已停用" : `已用 ${usage(value.usedBytes)} MB`}</p>
            </div>
            <label className="cache-limit">
              <span>上限</span>
              <GlassInput size="sm" clearable={false} className="w-[88px]" type="number" inputMode="numeric" aria-label={`${label}上限`} required min={0}
                max={102400} step={1} value={input} disabled={busy}
                onValueChange={value => setDraft(previous => ({ ...previous, [id]: value }))}/>
              <span>MB</span>
            </label>
            <div className="cache-settings-actions">
              <Button type="submit" variant="primary" disabled={busy || !input || Number(input) === value.limitMb}>保存</Button>
              <Button type="button" aria-label={`清理${label}`} disabled={busy || value.usedBytes === 0}
                onClick={() => void run(() => cacheCommand("clear", { kind: id }), `${label}已清理`)}>清理</Button>
            </div>
          </form>;
        })}
      </Panel>
      <p className="cache-settings-hint">视频和字幕按磁盘占用统计。将视频上限设为 0 可停用两项缓存。</p>
      <Panel as="div" className="cache-settings-managed">
        {[
          { id: "http", title: "HTTP 响应与播放清单", size: state.http.usedBytes, note: "内存缓存" },
          { id: "plugins", title: "插件下载缓存", size: state.plugins.usedBytes, note: "宿主自动管理" },
          { id: "content", title: "页面与搜索缓存", size: state.content.usedBytes, note: "页面快照按磁盘占用统计" },
          { id: "subtitles", title: "字幕缓存", size: state.subtitles.usedBytes, note: "播放时暂存的字幕" },
          { id: "model", title: "模型缓存", size: "usedBytes" in state.model ? state.model.usedBytes : undefined,
            note: "busy" in state.model && state.model.busy ? "正在下载或安装" : "不计入额度",
            disabled: "busy" in state.model && state.model.busy },
        ].map(({ id, title, size, note, disabled }) =>
          <div key={id} className="cache-settings-row">
            <div>
              <h2>{title}</h2>
              <p>{size === undefined ? note : `已用 ${usage(size)} MB · ${note}`}</p>
            </div>
            <Button type="button" aria-label={`清理${title}`} disabled={busy || disabled || (!size && id !== "content")}
              onClick={() => void run(() => id === "model" ? cacheCommand("state", {}, true)
                : cacheCommand("clear", { kind: id }), `${title}已清理`)}>清理</Button>
          </div>
        )}
        <div className="cache-settings-row">
          <div><h2>离线下载</h2><p>已用 {usage(state.downloads.usedBytes)} MB · 在片库的下载列表中管理</p></div>
        </div>
      </Panel>
      {"error" in state.model && <p role="alert" className="cache-settings-error">{state.model.error}</p>}
    </> : error ? <Button disabled={busy} onClick={() => void run(() => cacheCommand("state"))}>重试</Button>
      : <p role="status">正在读取缓存设置…</p>}
    {error && <p role="alert" className="cache-settings-error">{error}</p>}
    {message && <p role="status">{message}</p>}
  </section>;
}
