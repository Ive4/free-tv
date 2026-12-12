import { invoke } from "@tauri-apps/api/core";
import { useEffect, useId, useRef, useState } from "react";
import { Button, GlassNativeSelect } from "../components/ui";
import { Checkbox } from "../components/liquid-glass/controls/Checkbox";
import { useGlassPreferences } from "../components/liquidGlassSupport";
import LoadingStatus, { LoadingSpinner } from "../components/LoadingStatus";
import { pluginCommand, pluginError, type InstalledPlugin } from "./client";
import type { PluginFailure } from "./protocol";
import { usePluginRequests } from "./usePluginRequests";
import type { ActiveImport } from "./usePluginImport";
import { useHost } from "./HostContext";
import { platform } from "../environment";
import type { ImportKind, Subscription, SubscriptionKind } from "./updateClient";
import { IChevronDown, IFileText, ILink, IList, IRefresh } from "../icons";

interface ImportItem {
  key: string; id: string; name: string; description: string; version: string; source: string;
  installedVersion?: string; error?: PluginFailure; kind?: ImportKind;
  groupId?: string; matchesInstalledOrigin?: boolean;
}
interface ImportSourceGroup { id: string; name: string; location: string }
export interface ImportPreview {
  token: string; name: string; description: string; items: ImportItem[]; updatesOnly: boolean;
  subscriptions: (Omit<Subscription, "id" | "kind"> & { kind: SubscriptionKind })[];
  groups?: ImportSourceGroup[];
}
export type RemoteImport = { kind: "locations"; locations: string[] } | { kind: "preview"; preview: ImportPreview };
interface ImportProgress { total: number; completed: number; failed: number; currentName: string }
interface UpdateStatus { id: string; status: "current" | "available" | "failed" | "noSource"; error?: PluginFailure }
type ReadKind = ImportKind | "auto";
const importKinds: { kind: ReadKind; label: string }[] = [
  { kind: "auto", label: "自动识别" },
  {
    kind: "hpp",
    label: "FreeTV 插件",
  },
  {
    kind: "tvbox",
    label: "TVBox 源",
  },
  {
    kind: "kazumi",
    label: "Kazumi 源",
  },
  { kind: "miru", label: "Miru 扩展" },
  { kind: "m3u", label: "M3U 直播列表" },
];
const newer = (next: string, current?: string) => {
  if (!current) return true;
  const a = next.split(".").map(Number), b = current.split(".").map(Number);
  for (let i = 0; i < 3; i++) if ((a[i] || 0) !== (b[i] || 0)) return (a[i] || 0) > (b[i] || 0);
  return false;
};

function defaultImportKeys(preview: ImportPreview | null, changedOnly: boolean): string[] {
  if (!preview) return [];
  const available = preview.items.filter(item => !item.error);
  const canSelect = (item: ImportItem) => !changedOnly || newer(item.version, item.installedVersion);
  if (!preview.groups?.length) return available.filter(canSelect).map(item => item.key);

  const byId = new Map<string, ImportItem[]>();
  for (const item of available) {
    const matches = byId.get(item.id);
    if (matches) matches.push(item);
    else byId.set(item.id, [item]);
  }

  const selected: string[] = [];
  for (const candidates of byId.values()) {
    const preferred = candidates.length === 1 ? candidates : candidates.filter(item => item.matchesInstalledOrigin);
    if (preferred.length === 1 && canSelect(preferred[0])) selected.push(preferred[0].key);
  }
  return selected;
}

function ImportProgressPanel({ task, onCancel }: { task: ActiveImport; onCancel: () => void }) {
  const [progress, setProgress] = useState<ImportProgress | null>(null);
  const [error, setError] = useState("");
  useEffect(() => {
    let live = true;
    let timer: number;
    const poll = async () => {
      try {
        const next = await pluginCommand<ImportProgress | null>("distribution.progress", { requestId: task.id });
        if (live && next) { setProgress(next); setError(""); }
      } catch (error) {
        if (live) setError(pluginError(error));
      }
      if (live) timer = window.setTimeout(poll, 350);
    };
    void poll();
    return () => { live = false; window.clearTimeout(timer); };
  }, [task.id]);
  const { total = task.total, completed = 0, failed = 0, currentName } = progress ?? {};
  return <section className="hpp-import-progress" aria-label="导入进度">
    <div className="hpp-section-title"><h2 className="inline-flex items-center gap-2"><LoadingSpinner size={14}/>正在后台导入</h2><span>已处理 {completed} / {total}</span></div>
    <progress aria-label="插件导入进度" max={total} value={completed}/>
    <p className="hpp-muted">成功 {completed - failed} · 失败 {failed}</p>
    <p className="hpp-muted">{task.stopping ? "正在取消…" : error ? `暂时无法读取进度 · ${error}` : currentName || "准备导入…"}</p>
    <div className="hpp-distribution-buttons"><Button size="sm" disabled={!progress || task.stopping} onClick={onCancel}>取消导入</Button></div>
  </section>;
}

export default function PluginDistribution({ plugins, reload, active, importResultId, remoteImport, onViewInstalled }: {
  plugins: InstalledPlugin[]; reload: () => Promise<void>;
  active: boolean; importResultId?: string; remoteImport?: RemoteImport; onViewInstalled: () => void;
}) {
  const { theme } = useGlassPreferences();
  const listId = useId();
  const request = usePluginRequests();
  const host = useHost();
  const { pluginImport: { start, cancel, retryFailed, running, result } } = host;
  const [kind, setKind] = useState<ReadKind>("auto");
  const [location, setLocation] = useState(() => remoteImport?.kind === "locations" ? remoteImport.locations.join("\n") : "");
  const [code, setCode] = useState("");
  const [preview, setPreview] = useState<ImportPreview | null>(() => remoteImport?.kind === "preview" ? remoteImport.preview : null);
  const [selected, setSelected] = useState<string[]>(() => defaultImportKeys(preview, false));
  const [pendingWork, setPendingWork] = useState<{ kind: string; label: string } | null>(null), [error, setError] = useState("");
  const busy = pendingWork !== null;
  const [downgrade, setDowngrade] = useState(false), [installOnly, setInstallOnly] = useState(false);
  const [updates, setUpdates] = useState<UpdateStatus[]>([]);
  const [directoryFiles, setDirectoryFiles] = useState<{ name: string; location: string }[]>([]);
  const token = useRef<string | null>(preview?.token ?? null);
  const mounted = useRef(false);
  const previewTitle = useRef<HTMLHeadingElement>(null);
  const resultsTitle = useRef<HTMLHeadingElement>(null);
  const focusedResult = useRef<string | null>(null);
  useEffect(() => {
    if (previewTitle.current?.getClientRects().length) previewTitle.current.focus();
  }, [preview]);
  useEffect(() => {
    if (!active || !importResultId || result?.id !== importResultId || focusedResult.current === importResultId) return;
    focusedResult.current = importResultId;
    resultsTitle.current?.focus();
  }, [active, importResultId, result?.id]);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      // StrictMode repeats effect setup when a received preview is already staged.
      queueMicrotask(() => {
        if (!mounted.current && token.current) void pluginCommand("distribution.discard", { token: token.current }).catch(() => {});
      });
    };
  }, []);
  const replacePreview = (next: ImportPreview | null, changedOnly = false) => {
    if (token.current && token.current !== next?.token) void pluginCommand("distribution.discard", { token: token.current }).catch(() => {});
    token.current = next?.token ?? null;
    setPreview(next);
    setSelected(defaultImportKeys(next, changedOnly));
  };
  const selectKind = (next: ReadKind) => {
    setKind(next);
    replacePreview(null);
    setDirectoryFiles([]);
    setError("");
    setUpdates([]);
  };
  const run = async (workKind: string, workLabel: string, work: () => Promise<void>) => {
    setPendingWork({ kind: workKind, label: workLabel }); setError("");
    try { await work(); } catch (e) { setError(pluginError(e)); }
    finally { setPendingWork(null); }
  };
  const read = async (input: { locations: string[] } | { content: string }) => {
    if ("locations" in input && !input.locations.length) return;
    replacePreview(null);
    setUpdates([]);
    replacePreview(await request<ImportPreview>("distribution.preview", { kind, ...input }));
  };
  const apply = () => {
    if (!preview || !start({ token: preview.token, selected, allowDowngrade: downgrade, installOnly })) return;
    // The background import now owns the preview token.
    token.current = null;
    replacePreview(null);
    setError("");
    setUpdates([]);
  };
  const saveSubscriptions = (workKind: string, previewToken: string, locations: string[]) => run(workKind, "正在保存订阅…", async () => {
    await request("subscriptions.save", { token: previewToken, locations });
    await host.refreshUpdates();
  });
  const locations = [...new Set(location.split(/\r?\n/).map(line => line.trim()).filter(Boolean))];
  const subscriptions = preview?.subscriptions.map(subscription => {
    const url = new URL(subscription.location);
    url.hash = "";
    const saved = host.updates.subscriptions.some(s => s.location === url.href && s.kind === subscription.kind);
    return { ...subscription, saved };
  }) ?? [];
  const unsavedLocations = subscriptions.filter(subscription => !subscription.saved).map(subscription => subscription.location);
  const selectedKeys = new Set(selected);
  const available = preview?.items.filter(item => !item.error) ?? [];
  const allKeys = defaultImportKeys(preview, false);
  const rowsByGroup = new Map<string | undefined, ImportItem[]>();
  for (const item of preview?.items ?? []) {
    const rows = rowsByGroup.get(item.groupId);
    if (rows) rows.push(item);
    else rowsByGroup.set(item.groupId, [item]);
  }
  const toggleItem = (item: ImportItem, checked: boolean) => {
    if (!checked) {
      setSelected(old => old.filter(key => key !== item.key));
      return;
    }
    const sameIdKeys = new Set(preview?.groups?.length
      ? preview.items.filter(candidate => candidate.id === item.id).map(candidate => candidate.key)
      : []);
    setSelected(old => [...old.filter(key => !sameIdKeys.has(key)), item.key]);
  };
  const renderItem = (item: ImportItem, index: number) => {
    const itemId = `${listId}-${index}-${item.key}`;
    return <div key={item.key} className="hpp-distribution-item flex items-start gap-2.5">
      <Checkbox id={itemId} size="sm" theme={theme} ariaLabel={`选择 ${item.name}`} checked={selectedKeys.has(item.key)} disabled={busy || !!item.error} onChange={checked => toggleItem(item, checked)} />
      <label htmlFor={itemId} className="min-w-0 flex-1 cursor-pointer"><strong>{item.name}</strong>{item.kind && <small>{importKinds.find(option => option.kind === item.kind)?.label}</small>}
        {item.id && <small>{item.id} {item.version && `· v${item.version}`}{item.installedVersion && ` · 已安装 v${item.installedVersion}`}</small>}
        {item.description && <small>{item.description}</small>}{item.source && item.source !== item.name && <small>{item.source}</small>}{item.error && <small className="hpp-danger">{item.error.message}</small>}</label>
    </div>;
  };
  const previewKinds = importKinds.filter(option => preview?.items.some(item => item.kind === option.kind));
  const canPickDirectory = platform === "android" && kind !== "tvbox" && kind !== "m3u";
  return <div className="plugin-distribution-grid">
    <section className="hpp-import"><h2><ILink size={18}/>读取来源</h2>
      <label className="hpp-read-kind">来源类型
        <GlassNativeSelect className="settings-select" value={kind} disabled={busy} onChange={event => {
          const next = importKinds.find(option => option.kind === event.target.value);
          if (next) selectKind(next.kind);
        }}>{importKinds.map(option => <option key={option.kind} value={option.kind}>{option.label}</option>)}</GlassNativeSelect>
      </label>
      <form className="hpp-distribution-location" onSubmit={e => {
        e.preventDefault();
        if (locations.length && !busy) void run("location", "正在读取插件…", () => read({ locations }));
      }}>
        <textarea aria-label="来源地址" placeholder="每行一个网址、GitHub 仓库（如 owner/repo）、本地路径或分享链接" rows={3} spellCheck={false}
          value={location} onChange={e => setLocation(e.target.value)}
          data-tv-fill-blocked={busy || undefined} />
        <Button size="sm" type="submit" loading={pendingWork?.kind === "location"} disabled={busy || !locations.length}>读取</Button>
      </form>
      {busy && <Button size="sm" onClick={() => request.cancelAll()}>取消当前操作</Button>}
    </section>
    <section className="plugin-local-import"><h2><IFileText size={18}/>本地文件</h2><div className="hpp-distribution-buttons">
        <Button variant="primary" size="sm" loading={pendingWork?.kind === "file"} disabled={busy} onClick={() => void run("file", "正在读取插件…", async () => {
          await read({ locations: await invoke<string[]>("pick_plugin_files", { kind: kind === "auto" ? null : kind }) });
        })}>读取文件</Button>
        {canPickDirectory && <Button size="sm" loading={pendingWork?.kind === "directory"} disabled={busy} onClick={() => void run("directory", "正在读取目录…", async () => {
          setDirectoryFiles(await invoke<{ name: string; location: string }[]>("pick_plugin_directory"));
        })}>选择列表所在目录</Button>}
      </div>
      {canPickDirectory && directoryFiles.length > 0 && <div
        className="hpp-distribution-buttons"
        aria-label="目录中的列表文件"
      >
        {directoryFiles.map(file => <Button size="sm" key={file.location} loading={pendingWork?.kind === `dir:${file.location}`} disabled={busy} onClick={() => void run(`dir:${file.location}`, "正在读取插件…", async () => {
          await read({ locations: [file.location] });
          setDirectoryFiles([]);
        })}>{file.name}</Button>)}
        <Button size="sm" disabled={busy} onClick={() => setDirectoryFiles([])}>关闭目录</Button>
      </div>}
      <details><summary data-tv-remote-confirm>粘贴内容<IChevronDown size={16}/></summary>
        <textarea aria-label="来源内容" placeholder="粘贴插件代码、配置、规则或分享链接" spellCheck={false} value={code} onChange={e => setCode(e.target.value)} />
        <Button size="sm" loading={pendingWork?.kind === "content"} disabled={busy || !code.trim()} onClick={() => void run("content", "正在读取插件…", () => read({ content: code.trim() }))}>读取内容</Button>
      </details>
    </section>
    {pendingWork && <LoadingStatus>{pendingWork.label}</LoadingStatus>}
    {error && <div className="hpp-error" role="alert">{error}</div>}
    {active && running && <ImportProgressPanel key={running.id} task={running} onCancel={cancel}/>}
    {preview && <section className="hpp-distribution-preview" aria-label="读取预览"><div className="hpp-section-title"><h2 ref={previewTitle} tabIndex={-1}>{preview.name}</h2><span>{preview.items.length} 个条目</span></div>
      {previewKinds.length > 0 && kind === "auto" && <p className="hpp-muted">已识别为 {previewKinds.map(option => option.label).join("、")}</p>}
      {preview.description && <p className="hpp-muted">{preview.description}</p>}
      {subscriptions.length > 0 && <div className="hpp-distribution-buttons">
        {unsavedLocations.length > 1 && <Button size="sm" loading={pendingWork?.kind === "save-subs"} disabled={busy} onClick={() => void saveSubscriptions("save-subs", preview.token, unsavedLocations)}>保存全部订阅（{unsavedLocations.length}）</Button>}
        {subscriptions.map(subscription => <Button size="sm" key={subscription.location} loading={pendingWork?.kind === `save-sub:${subscription.location}`} disabled={busy || subscription.saved}
          onClick={() => void saveSubscriptions(`save-sub:${subscription.location}`, preview.token, [subscription.location])}>
          {subscription.saved ? "已保存订阅" : "保存订阅"} · {subscription.name}
        </Button>)}
      </div>}
      {allKeys.length > 0 && <Checkbox size="sm" theme={theme} className="hpp-check" ariaLabel="全选可导入条目" label="全选可导入条目" disabled={busy} checked={allKeys.every(key => selectedKeys.has(key))} onChange={checked => setSelected(checked ? allKeys : [])} />}
      <div className="hpp-distribution-items">
        {rowsByGroup.get(undefined)?.map(renderItem)}
        {preview.groups?.map(group => <fieldset className="hpp-distribution-group" key={group.id}>
          <legend>{group.name}</legend>
          {group.location !== group.name && <small className="hpp-muted">{group.location}</small>}
          {rowsByGroup.get(group.id)?.map(renderItem)}
        </fieldset>)}
      </div>
      {!preview.updatesOnly && available.length > 0 && <div className="hpp-distribution-buttons">
        <Checkbox size="sm" theme={theme} className="hpp-check" ariaLabel="允许导入更低版本" label="允许导入更低版本" checked={downgrade} disabled={busy} onChange={setDowngrade} />
        <Checkbox size="sm" theme={theme} className="hpp-check" ariaLabel="仅安装，暂不启用" label="仅安装，暂不启用" checked={installOnly} disabled={busy} onChange={setInstallOnly} />
      </div>}
      <div className="hpp-distribution-buttons"><Button variant="primary" size="sm" disabled={busy || !!running || !selected.length} onClick={apply}>{preview.updatesOnly ? "安装所选更新" : "导入所选"}（{selected.length}）</Button><Button size="sm" disabled={busy} onClick={() => replacePreview(null)}>关闭预览</Button></div>
    </section>}
    {result && <section className="hpp-distribution-results" aria-label="插件导入结果">
      <div className="hpp-section-title"><h3 ref={resultsTitle} tabIndex={-1}>导入结果</h3>
        {result.stage === "complete" && (result.retry || result.installed.length > 0) && <div className="hpp-distribution-buttons">
          {result.retry && <Button variant="primary" size="sm" onClick={retryFailed}>重试失败项（{result.retry.selected.length}）</Button>}
          {result.installed.length > 0 && <Button size="sm" onClick={onViewInstalled}>查看已安装</Button>}
        </div>}
      </div>
      {result.stage === "failed" ? <p className="hpp-danger">{result.message}</p> : <>
        {result.retryError && <p className="hpp-danger" role="alert">{result.retryError}</p>}
        {result.items.map(item => <p key={item.key} className={item.error || item.plugin?.error ? "hpp-danger" : "hpp-muted"}>
          {item.plugin?.meta.name || item.name || item.id || "文件"} · {item.error ? item.error.message : item.plugin?.error ? `已安装，初始化失败：${item.plugin.error.message}` : item.plugin?.enabled ? "已安装并启用" : "已安装，未启用"}
        </p>)}
      </>}
    </section>}
    {!!updates.length && <section className="hpp-distribution-results" aria-label="插件更新检查结果"><h3>更新检查</h3>{updates.map((item, i) => <p className={item.status === "failed" ? "hpp-danger" : "hpp-muted"} key={item.id + i}>
      {plugins.find(p => p.meta.id === item.id)?.meta.name || item.id} · {item.error?.message || (item.status === "available" ? "有新版本，可在上方选择安装" : item.status === "noSource" ? "没有更新地址" : "已是最新版本")}
    </p>)}</section>}
    <section className="hpp-subscriptions" aria-label="插件订阅"><div className="hpp-section-title"><h2><IList size={18}/>插件订阅</h2><span>{host.updates.subscriptions.length} 个列表</span></div>
      {host.updates.subscriptions.length ? host.updates.subscriptions.map(subscription => <div className="hpp-subscription" key={subscription.id}><div><strong>{subscription.name}</strong><small>{subscription.location}</small>{subscription.description && <p>{subscription.description}</p>}</div>
        <Button size="sm" loading={pendingWork?.kind === `refresh-sub:${subscription.id}`} disabled={busy} onClick={() => void run(`refresh-sub:${subscription.id}`, "正在刷新订阅…", async () => { setUpdates([]); replacePreview(await request<ImportPreview>("subscriptions.refresh", { id: subscription.id }), true); })}>刷新订阅 · {subscription.name}</Button>
        <Button size="sm" loading={pendingWork?.kind === `remove-sub:${subscription.id}`} disabled={busy} onClick={() => void run(`remove-sub:${subscription.id}`, "正在取消订阅…", async () => { await request("subscriptions.remove", { id: subscription.id }); await host.refreshUpdates(); })}>取消订阅 · {subscription.name}</Button></div>) : <p className="hpp-muted">远程来源列表可在导入预览中保存为订阅。</p>}
    </section>
    <section className="hpp-update-queue" aria-label="插件更新队列"><div className="hpp-section-title"><h2><IRefresh size={18}/>插件更新</h2>
        <Button size="sm" loading={pendingWork?.kind === "updates-check"} disabled={busy || !plugins.length} onClick={() => void run("updates-check", "正在检查插件更新…", async () => {
          const result = await request<{ preview: ImportPreview; statuses: UpdateStatus[] }>("updates.check", { ids: plugins.map(p => p.meta.id) });
          replacePreview(result.preview.items.length ? result.preview : null); if (!result.preview.items.length) void pluginCommand("distribution.discard", { token: result.preview.token });
          setUpdates(result.statuses);
          await host.refreshUpdates();
        })}>检查插件更新</Button>
    </div>{host.updates.items.map(item => <div className="hpp-subscription" key={item.id}><div><strong>{item.name} · v{item.version}</strong><small>{item.error?.message || ({available:"有新版本",deferred:"等待播放结束后安装",installed:"已更新",current:"已是此版本或更高版本",failed:"更新失败，可重新检查或恢复上一版本"})[item.status]}</small></div>
      {["available","deferred"].includes(item.status)&&<Button size="sm" loading={pendingWork?.kind === `update-install:${item.id}`} disabled={busy} onClick={() => void run(`update-install:${item.id}`, "正在安装插件更新…", async () => { await request("updates.install", { ids: [item.id] }); if (preview?.updatesOnly) replacePreview(null); await host.refreshUpdates(); await reload(); })}>安装更新 · {item.name}</Button>}
      <Button size="sm" loading={pendingWork?.kind === `update-dismiss:${item.id}`} disabled={busy} onClick={() => void run(`update-dismiss:${item.id}`, "正在忽略更新…", async () => { await request("updates.dismiss", { id: item.id }); await host.refreshUpdates(); })}>忽略更新 · {item.name}</Button>
    </div>)}</section>
  </div>;
}
