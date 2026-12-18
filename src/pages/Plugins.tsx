import { useEffect, useId, useMemo, useRef, useState, type CSSProperties, type PointerEvent as ReactPointerEvent, type ReactNode } from "react";
import { Button, GlassNativeSelect, IconButton, SegmentedControl } from "../components/ui";
import { InlineLoading, LoadingSpinner } from "../components/LoadingStatus";
import { Checkbox } from "../components/liquid-glass/controls/Checkbox";
import { Switch } from "../components/liquid-glass/controls/Switch";
import { GlassCard } from "../components/liquid-glass/glass-card";
import { GlassInput } from "../components/liquid-glass/glass-input";
import { IBack, ICheck, IChevR, ICpu, IFileText, IList, IPlugin, IPlus, IRefresh, ISearch, ISource, ITrash } from "../icons";
import { pluginCommand, pluginError, type InstalledPlugin } from "../plugins/client";
import { pendingUpdates, type UpdateNotice } from "../plugins/updateClient";
import type { Endpoint, Setting } from "../plugins/protocol";
import { usePluginRequests } from "../plugins/usePluginRequests";
import PluginForms from "../plugins/PluginForms";
import PluginDistribution, { type RemoteImport } from "../plugins/PluginDistribution";
import { PlaybackDiagnosisView } from "../plugins/PlaybackDiagnosisView";
import PluginListFeedback from "../plugins/PluginListFeedback";
import PluginConfigSync from "../plugins/PluginConfigSync";
import PluginRepairPanel from "../plugins/PluginRepairPanel";
import { useHost } from "../plugins/HostContext";
import { isAndroidTv, isMobile } from "../environment";
import { registerBackHandler } from "../back";
const compact = isMobile && !isAndroidTv;
import "../plugins/cinema-management.css";
import { movedBefore } from "../plugins/HomeArrangement";
import { filterGroup, groupPlugins, SourceCheckLabel, sourceCheckLabels, SourceTypeLabel, sourceType, type SourceGroup } from "../plugins/sourceGroups";
import { canCheckSource, canScanSource, type SourceCheckProgress, type SourceCheckScope } from "../plugins/useSourceChecks";
import { FREETV_DIALOG_OPTICS, useGlassPreferences } from "../components/liquidGlassSupport";

type DetailSelection = Exclude<SourceCheckScope, { kind: "all" }>;
type AvailabilityMode = "invalid" | "restore" | "undo";
type AvailabilityTarget = { id: string; revision: string };

const sourceStates = { enabled: "启用", disabled: "禁用", invalid: "无效" };
const sourceState = (plugin: InstalledPlugin) => !plugin.enabled ? "disabled" : plugin.sourceInvalid ? "invalid" : "enabled";
const availabilityTarget = (plugin: InstalledPlugin) => ({ id: plugin.meta.id, revision: plugin.revision });

function SourceStateLabel({ plugin }: { plugin: InstalledPlugin }) {
  const state = sourceState(plugin);
  return <span className="source-check-label" data-state={state}>{sourceStates[state]}</span>;
}

const statuses: Record<InstalledPlugin["status"], string> = { ready: "已就绪", unloaded: "待加载", failed: "运行失败", incompatible: "不兼容", disabled: "已停用" };
function ErrorMessage({ error }: { error: string }) { return error ? <div className="hpp-error" role="alert">{error}</div> : null; }
function SourceAddress({ address }: { address: string }) {
  const [message, setMessage] = useState("");
  const value = useRef<HTMLElement>(null);
  async function copy() {
    try {
      await navigator.clipboard.writeText(address);
      setMessage("已复制");
    } catch {
      const text = value.current;
      const selection = window.getSelection();
      if (!text || !selection) return;
      const range = document.createRange();
      range.selectNodeContents(text);
      selection.removeAllRanges();
      selection.addRange(range);
      setMessage("地址已选中");
    }
  }
  return <div className="source-address"><code ref={value} title={address}>{address}</code>
    <Button size="sm" onClick={() => void copy()}>{message || "复制"}</Button>
  </div>;
}

function SourceCheckProgressView({ progress }: { progress: SourceCheckProgress }) {
  const { completed, total, running, stopped, activeIds, error } = progress;
  const label = running ? (stopped ? "正在停止 · 已检测" : "已检测") : (stopped ? "已停止 · 已检测" : "检测完成");
  return <div className="source-detail-progress">
    <div className="source-detail-progress-status" role="status">
      <strong>{label} {completed} / {total}</strong>
      {running && <span className="inline-flex items-center gap-1.5"><LoadingSpinner size={12}/>正在检测 {activeIds.size} 个</span>}
    </div>
    {running && <progress aria-label="检测进度" max={total} value={completed}/>}
    <ErrorMessage error={error}/>
  </div>;
}

function SourceCheckAction({ scope, plugins, label, disabled, ownProgress, showQuery, savedQuery, onSaveQuery }: {
  scope: DetailSelection;
  plugins: InstalledPlugin[];
  label: string;
  disabled: boolean;
  ownProgress: SourceCheckProgress | null;
  showQuery?: boolean;
  savedQuery?: string;
  onSaveQuery?: (query: string) => Promise<void>;
}) {
  const { prefs, sourceChecks: { progress, run, stop } } = useHost();
  const initialQuery = savedQuery ?? prefs.sourceCheckDefaultQuery;
  const [query, setQuery] = useState(initialQuery);
  const [saving, setSaving] = useState(false);
  useEffect(() => {
    setQuery(savedQuery ?? prefs.sourceCheckDefaultQuery);
  }, [savedQuery, prefs.sourceCheckDefaultQuery]);

  if (ownProgress?.running) {
    return <Button size="sm" disabled={ownProgress.stopped} onClick={stop}
      aria-label={scope.kind === "group" ? "停止检测此组" : "停止检测此来源"}>
      {ownProgress.stopped ? "停止中" : "停止"}
    </Button>;
  }
  if (showQuery) {
    const trimmed = query.trim();
    const currentSaved = savedQuery?.trim() ?? "";
    const isModified = trimmed !== (currentSaved || prefs.sourceCheckDefaultQuery.trim())
      || (currentSaved !== "" && trimmed === "");
    const handleSave = async () => {
      if (!onSaveQuery || saving) return;
      setSaving(true);
      try {
        await onSaveQuery(trimmed === prefs.sourceCheckDefaultQuery.trim() && !currentSaved ? trimmed : trimmed);
      } finally {
        setSaving(false);
      }
    };
    return <form className="source-check-query" onSubmit={event => {
      event.preventDefault();
      void run(plugins, scope, trimmed || undefined);
    }}>
      <GlassInput size="sm" className="source-check-query-input" aria-label="用于检测的片名" placeholder={prefs.sourceCheckDefaultQuery} value={query} maxLength={200}
        disabled={disabled || saving || progress?.running} onValueChange={setQuery}/>
      <Button variant="primary" size="sm" type="submit" disabled={disabled || saving || progress?.running}>测试</Button>
      {onSaveQuery && <Button size="sm" loading={saving} disabled={disabled || progress?.running || !isModified}
        onClick={() => void handleSave()}>{saving ? "保存中" : "保存"}</Button>}
    </form>;
  }
  return <Button variant="primary" size="sm" disabled={disabled || progress?.running}
    onClick={() => void run(plugins, scope)}>{label}</Button>;
}

function SourceGroupDetail({ group, onSelectPlugin, onClose, onMark, busy, pendingAction, pendingUpdateById, updateFeedback, onCheckUpdates, onInstallUpdates }: {
  group: SourceGroup;
  onSelectPlugin: (id: string) => void;
  onClose: () => void;
  onMark: (plugins: InstalledPlugin[]) => void;
  busy: boolean;
  pendingAction: string | null;
  pendingUpdateById: Map<string, UpdateNotice>;
  updateFeedback: { scope: string; message: string; isError?: boolean } | null;
  onCheckUpdates: (ids: string[], scope: string, actionKey: string) => Promise<void>;
  onInstallUpdates: (ids: string[], scope: string, actionKey: string) => Promise<void>;
}) {
  const { sourceChecks: { progress } } = useHost();
  const ownProgress = progress?.scope.kind === "group" && progress.scope.key === group.key ? progress : null;
  const counts = { available: 0, review: 0, unavailable: 0, unchecked: 0 };
  const labels = { ...sourceCheckLabels, unchecked: "未检测" };
  const eligible = group.plugins.filter(canScanSource);
  const candidates = eligible.filter(plugin => plugin.sourceCheck?.state === "unavailable");
  for (const plugin of eligible) counts[plugin.sourceCheck?.state ?? "unchecked"]++;
  const groupPending = group.plugins.map(plugin => pendingUpdateById.get(plugin.meta.id)).filter((item): item is UpdateNotice => Boolean(item));
  const groupCheckFeedback = updateFeedback?.scope === `group:${group.key}` ? updateFeedback : null;

  return <section className="source-group-detail" aria-label="分组详情">
    <header className="source-group-detail-header">
      <div>
        <h2>{group.name}</h2>
        <p><SourceTypeLabel type={group.type}/> {group.plugins.length} 个插件 · {eligible.length} 个可检测</p>
      </div>
      <div className="source-group-detail-actions">
        <SourceCheckAction scope={{ kind: "group", key: group.key }} plugins={group.plugins} label="检测"
          disabled={busy || !eligible.length} ownProgress={ownProgress}/>
        <Button size="sm" loading={pendingAction === `updates:group:${group.key}`} disabled={busy || !group.plugins.length}
          onClick={() => void onCheckUpdates(group.plugins.map(plugin => plugin.meta.id), `group:${group.key}`, `updates:group:${group.key}`)}>
          {pendingAction !== `updates:group:${group.key}` && <IRefresh size={14}/>}检查更新
        </Button>
        {groupPending.length > 0 && <Button variant="primary" size="sm" loading={pendingAction === `updates:install-group:${group.key}`} disabled={busy}
          onClick={() => void onInstallUpdates(groupPending.map(item => item.id), `group:${group.key}`, `updates:install-group:${group.key}`)}>
          更新（{groupPending.length}）
        </Button>}
        {candidates.length > 0 && <Button size="sm" disabled={busy || progress?.running} onClick={() => onMark(candidates)}>标记无效</Button>}
        {!compact && <Button size="sm" onClick={onClose}>收起</Button>}
      </div>
    </header>
    {group.address && <SourceAddress key={group.address} address={group.address}/>}
    {groupCheckFeedback && <p className={groupCheckFeedback.isError ? "hpp-error" : "hpp-muted"} role="status">{groupCheckFeedback.message}</p>}
    {ownProgress && <SourceCheckProgressView progress={ownProgress}/>}
    <dl className="source-group-check-summary">
      {(counts.review > 0 ? (["available", "review", "unavailable", "unchecked"] as const) : (["available", "unavailable", "unchecked"] as const)).map(state =>
        <div key={state}>
          <dt>{labels[state]}</dt>
          <dd className="source-check-label" data-state={state}>{counts[state]}</dd>
        </div>
      )}
    </dl>
    <h3>组内插件</h3>
    <ul className="source-group-detail-members">
      {group.plugins.map(plugin => <li key={plugin.meta.id}>
        <button type="button" onClick={() => onSelectPlugin(plugin.meta.id)}>
          <span className="source-group-member-name">{plugin.meta.name}</span>
          <span className="source-group-member-status">
            {progress?.activeIds.has(plugin.meta.id) ? <span className="source-check-label" data-state="running"><LoadingSpinner size={12}/>检测中</span>
              : plugin.meta.kind === "resolver" ? <span className="hpp-muted">解析器</span>
              : <><SourceStateLabel plugin={plugin}/>{canScanSource(plugin) && plugin.sourceCheck && <SourceCheckLabel check={plugin.sourceCheck}/>}</>}
            {pendingUpdateById.has(plugin.meta.id) && <span className="source-check-label" data-state="review">有更新</span>}
          </span>
          <IChevR size={14}/>
        </button>
      </li>)}
    </ul>
  </section>;
}

type BatchDialogMode = "invalid" | "cleanup";

const batchDialogCopy: Record<BatchDialogMode, {
  titleId: string;
  title: string;
  description: string;
  confirmText: (count: number) => string;
  danger?: boolean;
}> = {
  invalid: {
    titleId: "source-invalid-title",
    title: "将片源标记为无效",
    description: "分类和搜索将隐藏这些片源及其内容。插件中心仍可复测，收藏和播放记录继续保留。",
    confirmText: count => `标记无效（${count}）`,
  },
  cleanup: {
    titleId: "source-cleanup-title",
    title: "清理无效资源",
    description: "将永久移除所选无效插件及其本地存储与 Cookie，此操作不可撤销。",
    confirmText: count => `清理（${count}）`,
    danger: true,
  },
};

function SourceBatchDialog({ mode, plugins, busy, error, onClose, onConfirm }: {
  mode: BatchDialogMode; plugins: InstalledPlugin[]; busy: boolean; error: string; onClose: () => void; onConfirm: (selected: InstalledPlugin[]) => void;
}) {
  const { theme } = useGlassPreferences();
  const listId = useId();
  const dialog = useRef<HTMLDialogElement>(null);
  const [selected, setSelected] = useState(() => new Set(plugins.map(plugin => plugin.meta.id)));
  useEffect(() => {
    const node = dialog.current!;
    node.showModal();
    return () => node.close();
  }, []);
  useEffect(() => registerBackHandler(() => { if (!busy) onClose(); return true; }, 30), [busy, onClose]);
  const copy = batchDialogCopy[mode];
  const chosen = plugins.filter(plugin => selected.has(plugin.meta.id));
  return <dialog ref={dialog} className="source-invalid-dialog" aria-labelledby={copy.titleId}
    onCancel={event => { event.preventDefault(); if (!busy) onClose(); }}>
    <GlassCard as="div" blur={12} tint={theme === "dark" ? 0.8 : 0.9} optics={FREETV_DIALOG_OPTICS} className="hg-dialog-glass-frame source-invalid-frame">
      <div className="hg-dialog-scroll source-invalid-scroll">
        <h2 id={copy.titleId}>{copy.title}</h2>
        <p className="hpp-muted">{copy.description}</p>
        <ErrorMessage error={error}/>
        <ul>{plugins.map((plugin, index) => {
          const itemId = `${listId}-${index}`;
          const note = mode === "cleanup" ? (plugin.sourceCheck?.reason || plugin.origin?.location || plugin.meta.id) : plugin.sourceCheck?.reason;
          return <li key={plugin.meta.id}><div className="flex items-start gap-2.5 py-2">
            <Checkbox id={itemId} size="sm" theme={theme} ariaLabel={plugin.meta.name} checked={selected.has(plugin.meta.id)} disabled={busy} onChange={checked => {
              const next = new Set(selected);
              if (checked) next.add(plugin.meta.id); else next.delete(plugin.meta.id);
              setSelected(next);
            }}/>
            <label htmlFor={itemId} className="cursor-pointer min-w-0 flex-1"><strong>{plugin.meta.name}</strong>{note && <small>{note}</small>}</label>
          </div></li>;
        })}</ul>
        <div className="source-invalid-actions">
          <Button autoFocus disabled={busy} onClick={onClose}>取消</Button>
          <Button variant={copy.danger ? "secondary" : "primary"} className={copy.danger ? "danger" : undefined} loading={busy} disabled={!chosen.length}
            onClick={() => onConfirm(chosen)}>{copy.confirmText(chosen.length)}</Button>
        </div>
      </div>
    </GlassCard>
  </dialog>;
}

export default function Plugins({onBack,focusId,importResultId,remoteImport}: {onBack:()=>void;focusId?:string;importResultId?:string;remoteImport?:RemoteImport}) {
  const host=useHost();
  const plugins=host.plugins.filter(p=>host.prefs.mature||!p.meta.mature);
  return <div className={`hpp-page hpp-plugins-page refined-page cinema-management${compact ? " refined-mobile" : ""}`}><ErrorMessage error={host.error}/><PluginManagement plugins={plugins} reload={host.reload} focusId={focusId} importResultId={importResultId} remoteImport={remoteImport} onBack={onBack}/></div>;
}
function PluginManagement({ plugins, reload, focusId = "", importResultId, remoteImport, onBack }: { plugins: InstalledPlugin[]; reload: () => Promise<void>; focusId?: string; importResultId?: string; remoteImport?: RemoteImport; onBack: () => void }) {
  const { theme } = useGlassPreferences();
  const request = usePluginRequests();
  const { plugins: installedPlugins, prefs, setPrefs, sourceChecks, pluginImport, pluginList, updates: hostUpdates, refreshUpdates } = useHost();
  const drag = useRef<{ id: string; kind: "source" | "resolver"; pointerId: number; startY: number; y: number; timer: number; active: boolean; targetId: string; after: boolean } | null>(null);
  const [dragging, setDragging] = useState<{ id: string; offsetY: number } | null>(null), [dropTarget, setDropTarget] = useState<{ id: string; edge: "before" | "after" } | null>(null);
  const [error, setError] = useState(""), [pendingAction, setPendingAction] = useState<string | null>(null);
  const [updateFeedback, setUpdateFeedback] = useState<{ scope: string; message: string; isError?: boolean } | null>(null);
  const busy = pendingAction !== null;
  const [selection, setSelection] = useState<DetailSelection | null>(focusId ? { kind: "plugin", id: focusId } : null);
  const [syncOpen, setSyncOpen] = useState(false);
  const [tab, setTab] = useState<"installed" | "import">(importResultId || remoteImport ? "import" : "installed");
  useEffect(() => { if (focusId) { setSelection({ kind: "plugin", id: focusId }); setSyncOpen(false); setTab("installed"); } }, [focusId]);
  useEffect(() => { if (importResultId) setTab("import"); }, [importResultId]);
  const perform = async (action: string, params: Record<string, unknown>, key = action) => {
    setPendingAction(key);
    setError("");
    try { await request(action, params); await reload(); return true; }
    catch (e) { setError(pluginError(e)); return false; }
    finally { setPendingAction(null); }
  };
  const checkUpdatesFor = async (ids: string[], scope: string, actionKey: string) => {
    if (!ids.length || busy) return;
    setPendingAction(actionKey);
    setError("");
    setUpdateFeedback(null);
    try {
      const res = await request<{ preview: { token: string }; statuses: { id: string; status: "current" | "available" | "failed" | "noSource" | "skipped"; error?: { message: string } }[] }>("updates.check", { ids });
      if (res.preview?.token) {
        void pluginCommand("distribution.discard", { token: res.preview.token }).catch(() => {});
      }
      await refreshUpdates();
      const available = res.statuses.filter(item => item.status === "available").length;
      const failed = res.statuses.filter(item => item.status === "failed");
      const noSource = res.statuses.filter(item => item.status === "noSource").length;
      let message = "";
      let isError = false;
      if (ids.length === 1) {
        const only = res.statuses[0];
        if (!only || only.status === "current") message = "已是最新版本";
        else if (only.status === "available") message = "发现新版本，可直接安装更新";
        else if (only.status === "noSource") message = "没有远程更新地址，可通过导入替换文件";
        else {
          message = only.error?.message || "检查更新失败";
          isError = only.status === "failed";
        }
      } else if (available > 0) {
        message = `发现 ${available} 个插件有更新`;
      } else if (failed.length === ids.length) {
        message = failed[0]?.error?.message || "检查更新失败";
        isError = true;
      } else if (noSource === ids.length) {
        message = "所选插件均没有远程更新地址";
      } else {
        const parts = ["已是最新版本"];
        if (noSource > 0) parts.push(`${noSource} 个无更新地址`);
        if (failed.length > 0) parts.push(`${failed.length} 个检查失败`);
        message = parts.join(" · ");
      }
      setUpdateFeedback({ scope, message, isError });
    } catch (e) {
      setUpdateFeedback({ scope, message: pluginError(e), isError: true });
    } finally {
      setPendingAction(null);
    }
  };
  const installUpdatesFor = async (ids: string[], scope: string, actionKey: string) => {
    if (!ids.length || busy) return;
    setPendingAction(actionKey);
    setError("");
    setUpdateFeedback(null);
    try {
      const state = await request<typeof hostUpdates>("updates.install", { ids });
      await refreshUpdates();
      await reload();
      const installed = ids.filter(id => state.items.find(item => item.id === id)?.status === "installed").length;
      const failed = ids.map(id => state.items.find(item => item.id === id)).filter(item => item?.status === "failed");
      if (failed.length && installed === 0) {
        setUpdateFeedback({ scope, message: failed[0]?.error?.message || "安装更新失败", isError: true });
      } else if (failed.length) {
        setUpdateFeedback({ scope, message: `已更新 ${installed} 个，${failed.length} 个失败`, isError: true });
      } else if (installed > 0) {
        setUpdateFeedback({ scope, message: ids.length === 1 ? "已更新到最新版本" : `已更新 ${installed} 个插件` });
      }
    } catch (e) {
      setUpdateFeedback({ scope, message: pluginError(e), isError: true });
    } finally {
      setPendingAction(null);
    }
  };
  const dismissUpdateFor = async (id: string, actionKey: string) => {
    if (busy) return;
    setPendingAction(actionKey);
    setError("");
    try {
      await request("updates.dismiss", { id });
      await refreshUpdates();
    } catch (e) {
      setError(pluginError(e));
    } finally {
      setPendingAction(null);
    }
  };
  const [filter,setFilter]=useState("");
  const [kindFilter,setKindFilter]=useState<"all" | "source" | "resolver">("all");
  const [sourceFilter, setSourceFilter] = useState("all");
  const [batchDialog, setBatchDialog] = useState<{ mode: BatchDialogMode; plugins: InstalledPlugin[] } | null>(null);
  const [lastMarked, setLastMarked] = useState<AvailabilityTarget[]>([]);
  const openMarkDialog = (candidates: InstalledPlugin[]) => { setError(""); setBatchDialog({ mode: "invalid", plugins: candidates }); };
  const openCleanupDialog = (candidates: InstalledPlugin[]) => { setError(""); setBatchDialog({ mode: "cleanup", plugins: candidates }); };
  const changeAvailability = async (mode: AvailabilityMode, targets: AvailabilityTarget[]) => {
    if (!await perform("source.setAvailability", { mode, targets }, `availability:${mode}`)) return;
    if (mode === "invalid") {
      setBatchDialog(null);
      setLastMarked(targets);
      setKindFilter("source");
      setSourceFilter("invalid");
    } else {
      setLastMarked(previous => previous.filter(target => !targets.some(item => item.id === target.id)));
      setSourceFilter("enabled");
    }
  };
  const cleanupInvalid = async (targets: InstalledPlugin[]) => {
    if (!targets.length || busy) return;
    setPendingAction("cleanup:invalid");
    setError("");
    const removedIds = new Set<string>();
    const failures: string[] = [];
    try {
      for (const plugin of targets) {
        try {
          await request("remove", { id: plugin.meta.id });
          removedIds.add(plugin.meta.id);
        } catch (e) {
          failures.push(`${plugin.meta.name}：${pluginError(e)}`);
        }
      }
      if (removedIds.size > 0) {
        await reload();
        await refreshUpdates();
        setLastMarked(previous => previous.filter(target => !removedIds.has(target.id)));
        if (selection?.kind === "plugin" && removedIds.has(selection.id)) setSelection(null);
      }
      setBatchDialog(null);
      if (failures.length > 0) {
        setError(failures.length === 1 ? failures[0] : `部分无效资源清理失败（${failures.length}）：${failures[0]}`);
      } else if (sourceFilter === "invalid") {
        setSourceFilter("all");
      }
    } finally {
      setPendingAction(null);
    }
  };
  const [expanded, setExpanded] = useState<Record<string, number>>({});
  const [standaloneLimit, setStandaloneLimit] = useState(40);
  const imported = pluginImport.result?.stage === "complete" ? pluginImport.result.installed : null;
  useEffect(() => {
    if (!imported?.length) return;
    setFilter("");
    setKindFilter("all");
    setSourceFilter("all");
    setExpanded(previous => {
      const next = { ...previous };
      for (const group of groupPlugins(imported)) {
        if (group.address) next[group.key] = Math.max(next[group.key] || 0, 20);
      }
      return next;
    });
  }, [imported]);
  const orderedPlugins = useMemo(() => [...plugins].sort((a,b) => {
    const ai=prefs.order.indexOf(a.meta.id), bi=prefs.order.indexOf(b.meta.id);
    return (ai<0?Number.MAX_SAFE_INTEGER:ai)-(bi<0?Number.MAX_SAFE_INTEGER:bi);
  }), [plugins,prefs.order]);
  const orderIds = (kind: "source" | "resolver") => installedPlugins
    .filter(p => (p.meta.kind === "resolver" ? "resolver" : "source") === kind)
    .map(p => p.meta.id)
    .sort((a,b) => {
      const ai=prefs.order.indexOf(a), bi=prefs.order.indexOf(b);
      return (ai<0?Number.MAX_SAFE_INTEGER:ai)-(bi<0?Number.MAX_SAFE_INTEGER:bi);
    });
  const commitOrder = (kind: "source" | "resolver", from: string, target: string, after: boolean) => {
    if (busy) return;
    const ids=orderIds(kind);
    let reordered=movedBefore(ids,from,target);
    if(after&&from!==target){reordered=reordered.filter(id=>id!==from);reordered.splice(reordered.indexOf(target)+1,0,from);}
    const sourceIds=kind==="source"?reordered:orderIds("source");
    const resolverIds=kind==="resolver"?reordered:orderIds("resolver");
    const installedIds=new Set(installedPlugins.map(p=>p.meta.id));
    setPrefs({order:[...sourceIds,...resolverIds,...prefs.order.filter(id=>!installedIds.has(id))]});
  };
  const clearDrag = () => {
    const current=drag.current;
    if(current)window.clearTimeout(current.timer);
    drag.current=null;setDragging(null);setDropTarget(null);
  };
  const beginDrag = (e: ReactPointerEvent<HTMLButtonElement>, id: string, kind: "source" | "resolver") => {
    if(e.button!==0||busy)return;
    e.preventDefault();
    const current={id,kind,pointerId:e.pointerId,startY:e.clientY,y:e.clientY,timer:0,active:false,targetId:id,after:false};
    drag.current=current;
    e.currentTarget.setPointerCapture(e.pointerId);
    current.timer=window.setTimeout(()=>{current.active=true;setDragging({id,offsetY:0});},280);
  };
  const moveDrag = (e: ReactPointerEvent<HTMLButtonElement>) => {
    const current=drag.current;
    if(!current||current.pointerId!==e.pointerId)return;
    current.y=e.clientY;
    if(!current.active){
      if(Math.abs(e.clientY-current.startY)>8){window.clearTimeout(current.timer);drag.current=null;}
      return;
    }
    e.preventDefault();
    setDragging({id:current.id,offsetY:e.clientY-current.startY});
    const target=document.elementsFromPoint(e.clientX,e.clientY).map(element=>element.closest<HTMLElement>("[data-plugin-id]")).find(element=>element&&element.dataset.pluginId!==current.id&&element.dataset.pluginKind===current.kind);
    if(!target?.dataset.pluginId){current.targetId=current.id;current.after=false;setDropTarget(null);return;}
    const rect=target.getBoundingClientRect();
    current.targetId=target.dataset.pluginId;
    current.after=e.clientY>rect.top+rect.height/2;
    setDropTarget({id:current.targetId,edge:current.after?"after":"before"});
  };
  const endDrag = (e: ReactPointerEvent<HTMLButtonElement>) => {
    const current=drag.current;
    if(current&&current.pointerId===e.pointerId&&current.active)commitOrder(current.kind,current.id,current.targetId,current.after);
    clearDrag();
  };
  const keyMove = (id: string, kind: "source" | "resolver", direction: -1 | 1) => {
    const ids=orderIds(kind), index=ids.indexOf(id), target=ids[index+direction];
    if(target)commitOrder(kind,id,target,direction<0);
  };
  const groups = useMemo(() => groupPlugins(orderedPlugins), [orderedPlugins]);
  const selectedPlugin = !syncOpen && selection?.kind === "plugin" ? plugins.find(p => p.meta.id === selection.id) : undefined;
  const selectedGroup = !syncOpen && selection?.kind === "group" ? groups.find(g => g.key === selection.key) : undefined;
  const parentGroup = selectedPlugin && groups.find(g => g.address && g.plugins.includes(selectedPlugin));
  const detailOpen = !!(selectedPlugin || selectedGroup || syncOpen);
  const showMobileDetail = compact && tab === "installed" && detailOpen;
  const closeDetail = () => syncOpen ? setSyncOpen(false) : setSelection(null);
  useEffect(() => {
    if (showMobileDetail) return registerBackHandler(() => { closeDetail(); return true; }, 20);
  }, [showMobileDetail, syncOpen]);
  const selectPlugin = (id: string) => { setSyncOpen(false); setSelection({ kind: "plugin", id }); };
  const selectGroup = (group: SourceGroup) => {
    setSyncOpen(false);
    setSelection({ kind: "group", key: group.key });
    setExpanded(old => old[group.key] ? old : { ...old, [group.key]: 20 });
  };
  const query = filter.trim().toLocaleLowerCase();
  const matchingGroups = groups.flatMap(group => {
    const matches = filterGroup(group, query, plugin =>
      (kindFilter === "all" || (plugin.meta.kind === "resolver" ? "resolver" : "source") === kindFilter)
      && (sourceFilter === "all" || (plugin.meta.kind !== "resolver" && sourceState(plugin) === sourceFilter)));
    return matches.length ? [{ group, matches }] : [];
  });
  const checkable = orderedPlugins.filter(canScanSource);
  const invalidSources = orderedPlugins.filter(plugin => plugin.meta.kind !== "resolver" && sourceState(plugin) === "invalid");
  const invalidCandidates = checkable.filter(plugin => plugin.sourceCheck?.state === "unavailable");
  const undoTargets = lastMarked.filter(target => orderedPlugins.some(plugin => plugin.meta.id === target.id
    && plugin.revision === target.revision && plugin.enabled && plugin.sourceInvalid && plugin.sourceCheck?.state === "unavailable"));
  const checkCounts = { available: 0, review: 0, unavailable: 0 };
  checkable.forEach(p => { if (p.sourceCheck) checkCounts[p.sourceCheck.state]++; });
  const progress = sourceChecks.progress;
  const pluginProgress = progress?.scope.kind === "plugin" && progress.scope.id === selectedPlugin?.meta.id ? progress : null;
  const checkSummary = checkCounts.available + checkCounts.review + checkCounts.unavailable > 0
    ? [
      `${checkCounts.available} 可用`,
      checkCounts.review > 0 ? `${checkCounts.review} 待复测` : "",
      `${checkCounts.unavailable} 无效`,
    ].filter(Boolean).join(" · ")
    : "";
  const scanStatus = progress?.running
    ? `${progress.auto ? "自动检测中 · " : ""}已检测 ${progress.completed} / ${progress.total} · 正在检测 ${progress.activeIds.size} 个`
    : [progress?.stopped ? "已停止" : "", checkSummary].filter(Boolean).join(" · ");
  const hasPlugins = plugins.length > 0;
  const pendingUpdateList = useMemo(() => pendingUpdates(hostUpdates), [hostUpdates]);
  const updateNoticeById = useMemo(() => new Map(hostUpdates.items.map(item => [item.id, item])), [hostUpdates.items]);
  const pendingUpdateById = useMemo(() => new Map(pendingUpdateList.map(item => [item.id, item])), [pendingUpdateList]);

  function renderPlugin(p: InstalledPlugin, showType: boolean) {
    const kind = p.meta.kind === "resolver" ? "resolver" : "source";
    const check = canScanSource(p) ? p.sourceCheck : undefined;
    const checking = progress?.activeIds.has(p.meta.id);
    const configuredEnabled = p.configuredEnabled ?? p.enabled;
    const pendingUpdate = pendingUpdateById.get(p.meta.id);
    return <article data-plugin-id={p.meta.id} data-plugin-kind={kind} className={`hpp-plugin ${selectedPlugin?.meta.id===p.meta.id?"is-selected":""} ${dragging?.id===p.meta.id?"is-dragging":""} ${dropTarget?.id===p.meta.id?`is-drop-${dropTarget.edge}`:""}`} style={dragging?.id===p.meta.id?({"--plugin-drag-y":`${dragging.offsetY}px`} as CSSProperties):undefined} key={p.meta.id}>
      <button className="hpp-plugin-heading plugin-select" aria-label={"查看 "+p.meta.name+" 的设置与日志"} aria-pressed={selectedPlugin?.meta.id===p.meta.id} onClick={() => selectPlugin(p.meta.id)}>
        {showType && <span className="hpp-plugin-icon refined-glyph" aria-hidden="true">{kind === "resolver" ? <IPlugin size={20}/> : <ISource size={20}/>}</span>}
        <div><h3 title={p.meta.name}>{p.meta.name}</h3><p className="source-plugin-meta">
          {kind === "source" && <SourceStateLabel plugin={p}/>}
          {checking ? <span className="source-check-label" data-state="running"><LoadingSpinner size={12}/>检测中</span>
            : check ? <SourceCheckLabel check={check}/> : <span>v{p.meta.version} · {kind==="resolver"?"解析器":"内容源"}</span>}
          {pendingUpdate && <span className="source-check-label" data-state="review">有更新</span>}
          {kind === "source" && p.detectedSiteChange && <span className="source-check-label" data-state="review">站点变更</span>}
          {p.imageDiagnostics?.recentFailure && <span className="source-check-label" data-state="review">图片异常</span>}
          {p.groupEnabled === false && configuredEnabled && <span className="hpp-muted">随组停用</span>}
          {showType && <SourceTypeLabel type={sourceType(p)}/>}
          {!check && !checking && (kind === "resolver" || p.status === "failed" || p.status === "incompatible") &&
            <span className={`plugin-source-status ${p.status}`}>{statuses[p.status]}</span>}
        </p></div>
      </button>
      <button className="plugin-reorder-handle" aria-label={`长按拖动 ${p.meta.name} 排序`} title="长按拖动排序；键盘可用上下方向键" disabled={busy} onPointerDown={e=>beginDrag(e,p.meta.id,kind)} onPointerMove={moveDrag} onPointerUp={endDrag} onPointerCancel={clearDrag} onLostPointerCapture={clearDrag} onKeyDown={e=>{if(e.key==="ArrowUp"||e.key==="ArrowDown"){e.preventDefault();keyMove(p.meta.id,kind,e.key==="ArrowUp"?-1:1);}}}>⠿</button>
      <Switch size="sm" theme={theme} color="#30d158" className="plugin-enable-switch" ariaLabel={"启用 "+p.meta.name} checked={configuredEnabled && !p.sourceInvalid} disabled={busy || p.sourceInvalid} onChange={next=>void perform("enable",{id:p.meta.id,enabled:next})}/>
    </article>;
  }
  return <><header className="hpp-header cinema-management-header">
    <button type="button" className="hg-back-button" aria-label="返回" onClick={showMobileDetail ? closeDetail : onBack}><IBack size={22}/></button>
    <h1>{showMobileDetail ? selectedPlugin?.meta.name ?? selectedGroup?.name ?? "插件中心" : "插件中心"}</h1>
    {tab === "installed" && pluginList.kind === "ready" && !showMobileDetail &&
      <Button size="sm" className="plugin-sync-trigger" aria-expanded={syncOpen}
        aria-controls={syncOpen ? "plugin-config-sync" : undefined} onClick={() => setSyncOpen(open => !open)}>
        <IRefresh size={16}/>WebDAV 同步
      </Button>}
    <nav className="hpp-provider-tabs" aria-label="插件中心分栏" hidden={showMobileDetail} data-tv-remote-confirm>
      <SegmentedControl className="plugin-management-segments" label="插件视图" value={tab} onChange={setTab} options={[
        { value: "installed", label: <><IList size={16}/>已安装
          {pluginList.kind === "ready" && (compact ? ` ${plugins.length}` : ` (${plugins.length})`)}</> },
        { value: "import", label: <><IPlus size={16}/>导入与订阅</> },
      ]}/>
    </nav>
  </header><div className="hpp-scroll"><div className="hpp-content">
    <div hidden={tab !== "import"} className="plugin-import-layout"><PluginDistribution plugins={plugins} reload={reload}
      active={tab === "import"} importResultId={importResultId} remoteImport={remoteImport} onViewInstalled={() => { setSyncOpen(false); setSelection(null); setTab("installed"); }}/></div>
    <div hidden={tab !== "installed"}>
    {pluginList.kind !== "ready" ? <div className="hpp-empty"><PluginListFeedback state={pluginList} retry={reload}/></div>
      : <div className={`refined-plugin-workspace${detailOpen ? " has-selection" : !hasPlugins ? " is-empty" : ""}`}><div className="refined-plugin-list">
    {(hasPlugins || progress?.running) && <div className="source-management-tools">
      {hasPlugins && <div className="plugin-list-toolbar">
        <div className="plugin-search-field">
          <GlassInput size="sm" start={<ISearch size={15}/>} className="w-full" type="search" aria-label="查找来源或订阅" placeholder="查找来源或订阅"
            value={filter} onValueChange={setFilter} onClear={() => setFilter("")}/>
        </div>
        {kindFilter !== "resolver" && <GlassNativeSelect className="plugin-state-filter" aria-label="片源状态"
          value={sourceFilter} onChange={event => setSourceFilter(event.target.value)}>
          <option value="all">全部状态</option>
          {Object.entries(sourceStates).map(([id, label]) => <option key={id} value={id}>仅{label}</option>)}
        </GlassNativeSelect>}
      </div>}
      <div className="plugin-list-toolbar">
        {hasPlugins && <SegmentedControl as="nav" className="plugin-kind-tabs" label="插件类型" value={kindFilter}
          options={[{ value: "all", label: "全部" }, { value: "source", label: "内容源" }, { value: "resolver", label: "解析器" }]}
          onChange={id => {
            setKindFilter(id);
            if (id === "resolver") setSourceFilter("all");
          }}/>}
        <div className="source-toolbar-actions">
          {hasPlugins && <Button size="sm" className="source-update-trigger" loading={pendingAction === "updates:check-all"} disabled={busy}
            onClick={() => void checkUpdatesFor(plugins.map(p => p.meta.id), "all", "updates:check-all")}>
            {pendingAction !== "updates:check-all" && <IRefresh size={16}/>}
            更新
          </Button>}
          <Button variant="primary" size="sm" className="source-scan-trigger" disabled={busy || (progress?.running ? progress.stopped : !checkable.length)}
            onClick={() => progress?.running ? sourceChecks.stop() : void sourceChecks.run(checkable, { kind: "all" })}>
            {!progress?.running && <ICheck size={16}/>}
            {progress?.running ? progress.stopped ? "停止中" : "停止" : "检测"}
          </Button>
        </div>
      </div>
      {(pendingUpdateList.length > 0 || updateFeedback?.scope === "all") && <div className="plugin-update-banner" role="status">
        <div className="plugin-update-banner-text">
          {pendingUpdateList.length > 0 && <strong>{pendingUpdateList.length} 个插件有更新{hostUpdates.policy.autoInstall ? "（将在播放结束后自动安装）" : ""}</strong>}
          {updateFeedback?.scope === "all" && <span className={updateFeedback.isError ? "hpp-danger" : "hpp-muted"}>{updateFeedback.message}</span>}
        </div>
        {pendingUpdateList.length > 0 && <div className="plugin-update-banner-actions">
          <Button variant="primary" size="sm" loading={pendingAction === "updates:install-all"} disabled={busy}
            onClick={() => void installUpdatesFor(pendingUpdateList.map(item => item.id), "all", "updates:install-all")}>
            全部更新（{pendingUpdateList.length}）
          </Button>
          <Button size="sm" disabled={busy} onClick={() => setTab("import")}>详情</Button>
        </div>}
      </div>}
      <div className="source-scan-feedback">
        <p className="source-scan-summary flex items-center gap-1.5" role="status">{progress?.running && <LoadingSpinner size={13}/>}{scanStatus}</p>
        {progress?.running && <progress aria-label="来源检测进度" max={progress.total} value={progress.completed}/>}
        {(invalidCandidates.length > 0 || undoTargets.length > 0 || invalidSources.length > 0) && <div className="source-scan-actions">
          {invalidCandidates.length > 0 && <Button size="sm" disabled={busy || progress?.running}
            onClick={() => openMarkDialog(invalidCandidates)}>标记无效（{invalidCandidates.length}）</Button>}
          {invalidCandidates.length > 0 && <Button size="sm" disabled={busy || progress?.running}
            onClick={() => void sourceChecks.run(invalidCandidates, { kind: "all" }, undefined, { includeInvalid: true })}>重测无效</Button>}
          {undoTargets.length > 0 && <Button size="sm" loading={pendingAction === "availability:undo"} disabled={busy || progress?.running}
            onClick={() => void changeAvailability("undo", undoTargets)}>撤销</Button>}
          {invalidSources.length > 0 && <Button size="sm" className="danger" loading={pendingAction === "cleanup:invalid"} disabled={busy || progress?.running}
            onClick={() => openCleanupDialog(invalidSources)}>清理无效（{invalidSources.length}）</Button>}
        </div>}
        {progress?.error && <ErrorMessage error={progress.error}/>}
      </div>
    </div>}
    <ErrorMessage error={error} />

    {!hasPlugins && <div className="hpp-empty"><ICpu size={40}/><h2>还没有安装插件</h2><p>导入数据源开始观看，或添加解析器拓展播放能力。</p><Button variant="primary" onClick={() => setTab("import")}>导入插件</Button></div>}
    {hasPlugins && !matchingGroups.length && <p className="hpp-muted">没有匹配的来源或订阅。</p>}
    <div className="hpp-installed source-roster">{(() => {
      let standaloneShown = 0;
      let standaloneHidden = 0;
      const entries = matchingGroups.map(({ group, matches }) => {
        const [plugin] = group.plugins;
        if (!group.address) {
          if (!query && standaloneShown >= standaloneLimit) {
            standaloneHidden++;
            return null;
          }
          standaloneShown++;
          const address = plugin.origin?.location;
          return <div className="source-roster-entry" key={group.key}>{renderPlugin(plugin, true)}
            {address && <code className="source-roster-address" title={address}>{address}</code>}
          </div>;
        }
        const open = !!query || !!expanded[group.key];
        const visible = expanded[group.key] || 20;
        const groupEnabled = plugin.groupEnabled ?? true;
        const enabled = group.plugins.filter(p => sourceState(p) === "enabled").length;
        const unavailable = group.plugins.filter(p => sourceState(p) === "invalid").length;
        return <section className="source-roster-entry" key={group.key}>
          <div className="source-group-header">
            <button type="button" className="source-group-heading" aria-label={group.name} aria-pressed={selectedGroup?.key === group.key}
              onClick={() => selectGroup(group)}>
              <strong title={group.name}>{group.name}</strong>
              <span className="source-group-total"><SourceTypeLabel type={group.type}/>
                {groupEnabled ? `${enabled} / ${group.plugins.length} 已启用${unavailable ? ` · ${unavailable} 无效` : ""}` : "整组已停用"}
              </span>
            </button>
            <IconButton size="sm" className="source-group-expand" aria-expanded={open} disabled={!!query}
              aria-label={`${open ? "收起" : "展开"} ${group.name}`}
              onClick={() => setExpanded(old => ({ ...old, [group.key]: open ? 0 : 20 }))}><IChevR size={14}/></IconButton>
            <Switch size="sm" theme={theme} color="#30d158" className="plugin-enable-switch" checked={groupEnabled} ariaLabel={`启用 ${group.name} 插件组`} disabled={busy}
              onChange={next => void perform("groups.enable", { id: plugin.meta.id, enabled: next })}/>
          </div>
          <code className="source-roster-address" title={group.address}>{group.address}</code>
          {open && <div className="source-group-members">{matches.slice(0, visible).map(p => renderPlugin(p, group.type === "聚合"))}
            {matches.length > visible && <Button size="sm" className="source-more" onClick={() => setExpanded(old => ({ ...old, [group.key]: visible + 20 }))}>显示更多（{visible} / {matches.length}）</Button>}
          </div>}
        </section>;
      });
      return <>
        {entries}
        {standaloneHidden > 0 && <Button size="sm" className="source-more" onClick={() => setStandaloneLimit(limit => limit + 40)}>显示更多插件（还有 {standaloneHidden} 个）</Button>}
      </>;
    })()}</div>
    </div><aside className="refined-plugin-detail" hidden={!hasPlugins && !detailOpen}>{syncOpen ? <PluginConfigSync busy={busy} setBusy={next => setPendingAction(next ? "sync" : null)}/>
      : selectedGroup ? <SourceGroupDetail group={selectedGroup} onSelectPlugin={selectPlugin} onClose={closeDetail} onMark={openMarkDialog} busy={busy}
          pendingAction={pendingAction} pendingUpdateById={pendingUpdateById} updateFeedback={updateFeedback}
          onCheckUpdates={checkUpdatesFor} onInstallUpdates={installUpdatesFor}/>
      : selectedPlugin ? <section aria-label="插件详情">
      <div className="plugin-overview"><span className="refined-glyph" aria-hidden="true">{selectedPlugin.meta.kind === "resolver" ? <IPlugin size={26}/> : <ISource size={26}/>}</span><div>
        <h2>{selectedPlugin.meta.name} <small>v{selectedPlugin.meta.version}</small></h2>
        <p>{selectedPlugin.meta.id} · {selectedPlugin.sourceInvalid && selectedPlugin.enabled ? "无效" : statuses[selectedPlugin.status]} <SourceTypeLabel type={sourceType(selectedPlugin)}/></p>
        <p>{selectedPlugin.meta.description}</p>
        {parentGroup ? <Button size="sm" className="source-parent-group" aria-label={`查看分组 ${parentGroup.name}`}
          onClick={() => selectGroup(parentGroup)}>{parentGroup.name}</Button>
          : <small>{selectedPlugin.origin?.collectionName||selectedPlugin.origin?.manifestName||selectedPlugin.source||"粘贴代码"}</small>}
        {!parentGroup && selectedPlugin.origin?.location && <SourceAddress key={selectedPlugin.origin.location} address={selectedPlugin.origin.location}/>}
      </div><Button size="sm" onClick={closeDetail}>收起</Button></div>
      <ErrorMessage error={selectedPlugin.error?.message||""}/>
      {selectedPlugin.meta.kind !== "resolver" && <>
        <div className="source-check-detail">
          <div>
            <h3>来源检测</h3>
            {!selectedPlugin.enabled ? <p>启用插件后可检测</p>
              : progress?.activeIds.has(selectedPlugin.meta.id) ? <span className="source-check-label" data-state="running"><LoadingSpinner size={12}/>检测中</span>
              : selectedPlugin.sourceCheck ? <SourceCheckLabel check={selectedPlugin.sourceCheck}/> : <span className="hpp-muted">未检测</span>}
            {selectedPlugin.enabled && selectedPlugin.sourceCheck?.reason && <p>{selectedPlugin.sourceCheck.reason}</p>}
          </div>
          <div className="source-detail-check-actions">
            <SourceCheckAction key={selectedPlugin.meta.id} scope={{ kind: "plugin", id: selectedPlugin.meta.id }} plugins={[selectedPlugin]}
              showQuery={selectedPlugin.methods.includes("search.search") || !!selectedPlugin.sourceCheck?.needsQuery}
              savedQuery={selectedPlugin.sourceCheckQuery}
              onSaveQuery={async nextQuery => {
                await perform("source.setCheckQuery", { id: selectedPlugin.meta.id, query: nextQuery });
              }}
              label={selectedPlugin.sourceCheck || selectedPlugin.sourceInvalid ? "复测" : "检测"}
              disabled={busy || !canCheckSource(selectedPlugin)} ownProgress={pluginProgress}/>
            {selectedPlugin.enabled && selectedPlugin.sourceInvalid && selectedPlugin.sourceCheck?.state === "available" &&
              <Button size="sm" loading={pendingAction === "availability:restore"} disabled={busy || progress?.running}
                onClick={() => void changeAvailability("restore", [availabilityTarget(selectedPlugin)])}>恢复启用</Button>}
            {invalidCandidates.includes(selectedPlugin) && <Button size="sm" disabled={busy || progress?.running}
              onClick={() => openMarkDialog([selectedPlugin])}>标记无效</Button>}
          </div>
        </div>
        {!!selectedPlugin.sourceCheck?.evidence?.length && <ul className="source-check-evidence" aria-label="检测证据">
          {selectedPlugin.sourceCheck.evidence.map((item, index) => <li key={index}>
            <strong>{item.label}</strong><span className="source-check-label" data-state={item.ok ? "available" : "unavailable"}>{item.message}</span>
          </li>)}
        </ul>}
        {selectedPlugin.sourceCheck?.diagnosis && <PlaybackDiagnosisView
          key={selectedPlugin.sourceCheck.diagnosis.requestId} diagnosis={selectedPlugin.sourceCheck.diagnosis}/>}
        {pluginProgress && <SourceCheckProgressView progress={pluginProgress}/>}
      </>}
      <PluginOptions key={selectedPlugin.meta.id+selectedPlugin.revision} plugin={selectedPlugin} reload={reload}>
        {(() => {
          const pluginUpdate = updateNoticeById.get(selectedPlugin.meta.id);
          const hasPendingUpdate = Boolean(pluginUpdate && ["available", "deferred"].includes(pluginUpdate.status));
          const pluginCheckFeedback = updateFeedback?.scope === `plugin:${selectedPlugin.meta.id}` ? updateFeedback : null;
          return <section className="plugin-maintenance">
            <h3>版本维护</h3>
            {hasPendingUpdate && pluginUpdate && <p className="plugin-maintenance-status" role="status">
              发现新版本 v{pluginUpdate.version}{pluginUpdate.status === "deferred" ? "（将在播放结束后安装）" : ""}
            </p>}
            {!hasPendingUpdate && pluginUpdate?.status === "failed" && <p className="hpp-error" role="alert">
              {pluginUpdate.error?.message || "更新失败，可重新检查或恢复上一版本"}
            </p>}
            {pluginCheckFeedback && (!hasPendingUpdate || pluginCheckFeedback.isError) && (
              <p className={pluginCheckFeedback.isError ? "hpp-error" : "plugin-maintenance-status"} role="status">
                {pluginCheckFeedback.message}
              </p>
            )}
            <div className="plugin-maintenance-actions">
              {hasPendingUpdate && pluginUpdate && <>
                <Button variant="primary" size="sm" loading={pendingAction === `updates:install:${selectedPlugin.meta.id}`} disabled={busy}
                  onClick={() => void installUpdatesFor([selectedPlugin.meta.id], `plugin:${selectedPlugin.meta.id}`, `updates:install:${selectedPlugin.meta.id}`)}>
                  更新 v{pluginUpdate.version}
                </Button>
                <Button size="sm" loading={pendingAction === `updates:dismiss:${selectedPlugin.meta.id}`} disabled={busy}
                  onClick={() => void dismissUpdateFor(selectedPlugin.meta.id, `updates:dismiss:${selectedPlugin.meta.id}`)}>
                  忽略
                </Button>
              </>}
              <Button size="sm" loading={pendingAction === `updates:check:${selectedPlugin.meta.id}`} disabled={busy}
                onClick={() => void checkUpdatesFor([selectedPlugin.meta.id], `plugin:${selectedPlugin.meta.id}`, `updates:check:${selectedPlugin.meta.id}`)}>
                {pendingAction !== `updates:check:${selectedPlugin.meta.id}` && <IRefresh size={16}/>}
                检查更新
              </Button>
              {selectedPlugin.enabled && selectedPlugin.status !== "ready" && <Button size="sm" loading={pendingAction === `retry:${selectedPlugin.meta.id}`} disabled={busy}
                onClick={() => void perform("retry", { id: selectedPlugin.meta.id }, `retry:${selectedPlugin.meta.id}`)}>重试</Button>}
              {selectedPlugin.canRestore && <Button size="sm" loading={pendingAction === `restore:${selectedPlugin.meta.id}`} disabled={busy}
                onClick={() => void perform("restore", { id: selectedPlugin.meta.id }, `restore:${selectedPlugin.meta.id}`)}>恢复旧版</Button>}
              <Button size="sm" disabled={busy} onClick={() => setTab("import")}>更新与订阅</Button>
              <Button size="sm" className="danger" loading={pendingAction === `remove:${selectedPlugin.meta.id}`} disabled={busy}
                onClick={() => { if (window.confirm("移除「" + selectedPlugin.meta.name + "」及其本地存储与 Cookie？")) void perform("remove", { id: selectedPlugin.meta.id }, `remove:${selectedPlugin.meta.id}`); }}>
                {pendingAction !== `remove:${selectedPlugin.meta.id}` && <ITrash size={16}/>}移除
              </Button>
            </div>
          </section>;
        })()}
      </PluginOptions>
    </section> : <div className="hpp-empty"><ICpu size={32}/><h2>插件详情</h2><p>从左侧选择插件或分组。</p></div>}</aside></div>}
    {batchDialog && <SourceBatchDialog mode={batchDialog.mode} plugins={batchDialog.plugins} busy={busy} error={error} onClose={() => setBatchDialog(null)}
      onConfirm={chosen => void (batchDialog.mode === "invalid"
        ? changeAvailability("invalid", chosen.map(availabilityTarget))
        : cleanupInvalid(chosen))}/>}
    </div>
  </div></div></>;
}

function PluginOptions({ plugin: p, reload, children }: { plugin: InstalledPlugin; reload: () => Promise<void>; children?: ReactNode }) {
  const { theme } = useGlassPreferences();
  const request = usePluginRequests();
  const [settings, setSettings] = useState<Record<string, unknown>>({}), [endpoints, setEndpoints] = useState<Endpoint[]>([]), [logs, setLogs] = useState<unknown[]>([]), [error, setError] = useState("");
  const [pendingOp, setPendingOp] = useState<string | null>(null);
  const busy = pendingOp !== null;
  const [endpointsLoading, setEndpointsLoading] = useState(false);
  const [logsLoading, setLogsLoading] = useState(false);
  const [probes, setProbes] = useState<{id:string;url:string;ok:boolean;latencyMs:number;status?:number;error?:string;finalUrl?:string;redirectedOrigin?:string;redirectStatus?:number}[]>([]);
  const [siteProbe, setSiteProbe] = useState<{url:string;ok:boolean;latencyMs:number;status?:number;error?:string;redirectedOrigin?:string;redirectStatus?:number;applied?:boolean} | null>(null);
  const effectiveSite = p.siteOverride?.url || p.endpoint?.url || p.siteBaseUrl || "";
  const [siteUrl, setSiteUrl] = useState(effectiveSite);
  const [siteFrom, setSiteFrom] = useState(p.siteOverride?.fromOrigin || p.siteBaseUrl || "");
  const [settingsLoaded, setSettingsLoaded] = useState(false), [notice, setNotice] = useState("");
  const canUseEndpoints = p.enabled && p.methods.includes("endpoints.list");
  const isSource = p.meta.kind !== "resolver";
  const needsOriginHint = !p.siteBaseUrl && !p.siteOverride?.fromOrigin && !p.methods.includes("endpoints.list");
  useEffect(() => {
    setSiteUrl(p.siteOverride?.url || p.endpoint?.url || p.siteBaseUrl || "");
    setSiteFrom(p.siteOverride?.fromOrigin || p.siteBaseUrl || "");
  }, [p.siteOverride?.url, p.siteOverride?.fromOrigin, p.endpoint?.url, p.siteBaseUrl]);
  useEffect(() => {
    void request<Record<string, unknown>>("settings.get", { id: p.meta.id }).then(values => { setSettings(values); setSettingsLoaded(true); }).catch(e => setError(pluginError(e)));
  }, [p.meta.id]);
  useEffect(() => {
    if (!canUseEndpoints) { setEndpointsLoading(false); return; }
    let live = true;
    setEndpointsLoading(true);
    void request<Endpoint[]>("endpoint.list", { id: p.meta.id, refresh: false })
      .then(list => { if (live) setEndpoints(list); })
      .catch(e => { if (live) setError(pluginError(e)); })
      .finally(() => { if (live) setEndpointsLoading(false); });
    return () => { live = false; };
  }, [p.meta.id, canUseEndpoints, request]);
  const update = async (action: string, data: Record<string, unknown>, message = "设置已保存", opKey = action) => {
    setPendingOp(opKey); setError(""); setNotice(""); setSiteProbe(null);
    try { await request(action, { id: p.meta.id, ...data }); await reload(); setNotice(message); }
    catch (e) { setError(pluginError(e)); }
    finally { setPendingOp(null); }
  };
  return <div className="hpp-options"><ErrorMessage error={error} />
    <div className="plugin-forms-column"><PluginForms plugin={p} /></div><div className="plugin-options-column">
    {isSource && <section className="plugin-site-section" aria-label="站点地址">
      <div className="plugin-site-header">
        <h3>站点地址</h3>
        {p.siteOverride && <span className="source-type-label">{p.siteOverride.auto ? "自动调整" : "自定义"}</span>}
        {p.detectedSiteChange && <span className="source-check-label" data-state="review">检测到变化</span>}
      </div>
      {p.detectedSiteChange && <div className="plugin-site-change" role="status">
        <div>
          <strong>检测到站点变更（HTTP {p.detectedSiteChange.status}）</strong>
          <p>{p.detectedSiteChange.fromOrigin} → {p.detectedSiteChange.toOrigin}{p.detectedSiteChange.finalStatus && (p.detectedSiteChange.finalStatus < 200 || p.detectedSiteChange.finalStatus >= 300) ? ` · 目标 HTTP ${p.detectedSiteChange.finalStatus}` : ""}</p>
        </div>
        <div className="plugin-site-actions">
          <Button variant="primary" size="sm" loading={pendingOp === "site.applyDetected"} disabled={busy} onClick={() => void update("site.applyDetected", {}, "已应用新站点")}>应用</Button>
          <Button size="sm" loading={pendingOp === "site.dismissDetected"} disabled={busy} onClick={() => void update("site.dismissDetected", {}, "已忽略本次变更")}>忽略</Button>
        </div>
      </div>}
      {canUseEndpoints && endpointsLoading && !endpoints.length && <InlineLoading>正在读取站点线路…</InlineLoading>}
      {canUseEndpoints && !!endpoints.length && <label className="hpp-setting">站点线路<GlassNativeSelect value={p.endpoint?.id || ""} disabled={busy} onChange={e => void update("endpoint.set", { endpointId: e.target.value })}>{endpoints.map(e => <option value={e.id} key={e.id}>{e.label || e.id} · {e.url}</option>)}</GlassNativeSelect></label>}
      {canUseEndpoints && <div className="hpp-distribution-buttons"><Button size="sm" loading={pendingOp === "endpoint.refresh"} disabled={busy} onClick={() => {
        setPendingOp("endpoint.refresh"); setError(""); setNotice(""); void request<Endpoint[]>("endpoint.list", {id:p.meta.id,refresh:true}).then(async r=>{setEndpoints(r);setProbes([]);await reload();}).catch(e=>setError(pluginError(e))).finally(()=>setPendingOp(null));
      }}>刷新线路</Button><Button size="sm" loading={pendingOp === "endpoint.probe"} disabled={busy} onClick={() => {
        setPendingOp("endpoint.probe"); setError(""); setNotice(""); void request<typeof probes>("endpoint.probe", {id:p.meta.id}).then(async r => { setProbes(r); await reload(); }).catch(e=>setError(pluginError(e))).finally(()=>setPendingOp(null));
      }}>探测线路</Button></div>}
      {!!probes.length && <ul className="hpp-probes">{probes.map(result=><li key={result.id}>{endpoints.find(e=>e.id===result.id)?.label||result.id} · {result.ok?`可达 · ${result.latencyMs} ms`:result.error||`HTTP ${result.status}`}{result.redirectedOrigin ? ` · 跳转至 ${result.redirectedOrigin} (${result.redirectStatus})` : ""}</li>)}</ul>}
      <form className="plugin-site-form" onSubmit={event => {
        event.preventDefault();
        const trimmed = siteUrl.trim();
        if (!trimmed || busy) return;
        void update("site.set", { url: trimmed, ...(needsOriginHint && siteFrom.trim() ? { fromOrigin: siteFrom.trim() } : {}) }, "站点地址已保存");
      }}>
        {needsOriginHint && <GlassInput size="sm" className="plugin-site-input" type="url" aria-label="原站点地址" placeholder="原站点，如 https://old.example"
          value={siteFrom} disabled={busy} onValueChange={setSiteFrom}/>}
        <GlassInput size="sm" className="plugin-site-input" type="url" aria-label="站点地址" placeholder={p.siteBaseUrl || "https://example.com"}
          value={siteUrl} disabled={busy} onValueChange={setSiteUrl}/>
        <div className="plugin-site-actions">
          <Button variant="primary" size="sm" type="submit" loading={pendingOp === "site.set"} disabled={busy || !siteUrl.trim()}>保存</Button>
          <Button size="sm" loading={pendingOp === "site.detect"} disabled={busy || !effectiveSite} onClick={() => {
            setPendingOp("site.detect"); setError(""); setNotice("");
            void request<NonNullable<typeof siteProbe>>("site.detect", { id: p.meta.id })
              .then(async res => { setSiteProbe(res); await reload(); })
              .catch(e => setError(pluginError(e)))
              .finally(() => setPendingOp(null));
          }}>检测</Button>
          {p.siteOverride && <Button size="sm" loading={pendingOp === "site.reset"} disabled={busy} onClick={() => void update("site.reset", {}, "已恢复默认站点")}>恢复默认</Button>}
        </div>
      </form>
      {(pendingOp === "endpoint.refresh" || pendingOp === "endpoint.probe" || pendingOp === "site.detect") && (
        <InlineLoading>{pendingOp === "endpoint.refresh" ? "正在刷新站点线路…" : pendingOp === "endpoint.probe" ? "正在探测站点线路…" : "正在检测站点连通性…"}</InlineLoading>
      )}
      {p.siteBaseUrl && p.siteOverride && <p className="plugin-site-base">默认：{p.siteBaseUrl}</p>}
      {siteProbe && <p className="hpp-muted" role="status">{siteProbe.redirectedOrigin
        ? (siteProbe.applied
          ? `检测到跳转至 ${siteProbe.redirectedOrigin}（HTTP ${siteProbe.redirectStatus}），已自动调整`
          : `检测到跳转至 ${siteProbe.redirectedOrigin}（HTTP ${siteProbe.redirectStatus}）`)
        : (siteProbe.ok ? `站点可达 · ${siteProbe.latencyMs} ms` : siteProbe.error || `HTTP ${siteProbe.status}`)}</p>}
      <div className="plugin-site-auto">
        <span>站点变化时自动调整</span>
        <Switch size="sm" theme={theme} color="#30d158" checked={!!p.siteAutoAdjust} ariaLabel="检测到站点变化时自动调整" disabled={busy}
          onChange={next => void update("site.setAutoAdjust", { enabled: next }, next ? "已开启站点自动调整" : "已关闭站点自动调整")}/>
      </div>
    </section>}
    <PluginRepairPanel key={p.meta.id} plugin={p} reload={reload} />
    <label className="hpp-setting"><span className="inline-flex items-center gap-1.5">代理访问{pendingOp === "proxy.plugin.set" && <LoadingSpinner size={13}/>}</span>
      <GlassNativeSelect value={p.proxyMode} disabled={busy} onChange={e => void update("proxy.plugin.set", { mode: e.target.value })}>
        <option value="default">跟随应用（{p.defaultProxyPolicy === "auto" ? "自动" : p.defaultProxyEnabled ? "使用默认代理" : "直连"}）</option>
        <option value="direct">直连</option>
        <option value="proxy">使用代理</option>
        <option value="auto">自动</option>
      </GlassNativeSelect>
    </label>
    {!!p.meta.settings?.length && !settingsLoaded && <InlineLoading>正在读取插件设置…</InlineLoading>}
    {p.meta.settings?.map(s => <div className="hpp-setting" key={s.key}><label htmlFor={`setting-${s.key}`}>{s.label}<small>{s.description}</small></label><SettingInput setting={s} theme={theme} value={settings[s.key]} disabled={busy || !settingsLoaded} onChange={v => setSettings(old => ({ ...old, [s.key]: v }))} /><Button size="sm" loading={pendingOp === `settings:${s.key}`} disabled={busy || !settingsLoaded} onClick={() => void update("settings.set", { key: s.key, value: settings[s.key] }, "设置已保存", `settings:${s.key}`)}>保存</Button></div>)}
    {notice && <p role="status" className="hpp-muted">{notice}</p>}
    <Button size="sm" loading={logsLoading} onClick={() => {
      setLogsLoading(true);
      void request<unknown[]>("logs", { id: p.meta.id }).then(setLogs).catch(e => setError(pluginError(e))).finally(() => setLogsLoading(false));
    }}>{!logsLoading && <IFileText size={16}/>}运行日志</Button>
    {!!logs.length && <pre className="hpp-logs">{logs.map(x => JSON.stringify(x)).join("\n")}</pre>}{children}</div>
  </div>;
}
function SettingInput({ setting: s, theme, value, disabled, onChange }: { setting: Setting; theme: "dark" | "light"; value: unknown; disabled: boolean; onChange: (v: unknown) => void }) {
  const id = `setting-${s.key}`;
  if (s.type === "switch") return <Checkbox id={id} size="sm" theme={theme} disabled={disabled} checked={value === true} onChange={onChange} />;
  if (s.type === "select") return <GlassNativeSelect id={id} disabled={disabled} value={String(value ?? "")} onChange={e => onChange(e.target.value)}>{s.options?.map(o => <option key={o.value} value={o.value}>{o.label}</option>)}</GlassNativeSelect>;
  return <GlassInput id={id} size="sm" className="hpp-setting-input" type={s.type === "number" ? "number" : s.type === "password" ? "password" : "text"} disabled={disabled} placeholder={s.placeholder} min={s.min} max={s.max} value={String(value ?? "")} onValueChange={v => onChange(s.type === "number" ? Number(v) : v)} />;
}
