import { invoke } from "@tauri-apps/api/core";
import { useEffect, useId, useRef, useState } from "react";
import { Button, GlassNativeSelect } from "../components/ui";
import { Checkbox } from "../components/liquid-glass/controls/Checkbox";
import { useGlassPreferences } from "../components/liquidGlassSupport";
import LoadingStatus, { LoadingSpinner } from "../components/LoadingStatus";
import {
  pluginCommand,
  pluginError,
  type InstalledPlugin,
  type InstalledSummary,
  type SourceCheck,
  type VersionRelation,
} from "./client";
import type { PluginFailure } from "./protocol";
import { usePluginRequests } from "./usePluginRequests";
import type { ActiveImport } from "./usePluginImport";
import { useHost } from "./HostContext";
import { platform } from "../environment";
import type { ImportKind, Subscription, SubscriptionKind, UpdateStatus } from "./updateClient";
import { SourceCheckLabel } from "./sourceGroups";
import ImportComparePanel from "./ImportComparePanel";
import { IChevronDown, IFileText, ILink, IList, IRefresh } from "../icons";

interface ImportItem {
  key: string; id: string; name: string; description: string; version: string; source: string;
  installedVersion?: string; error?: PluginFailure; kind?: ImportKind;
  groupId?: string; matchesInstalledOrigin?: boolean;
  versionRelation?: VersionRelation;
  installedSummary?: InstalledSummary;
  replacesId?: string;
}
interface ImportSourceGroup { id: string; name: string; location: string }
export interface PreviewLoadingState {
  completedSources: number;
  totalSources: number;
  currentSource: string;
  active: boolean;
}
interface PreviewProgress {
  revision: number;
  preview?: ImportPreview;
  unchanged?: boolean;
}
export interface ImportPreview {
  token: string; name: string; description: string; items: ImportItem[]; updatesOnly: boolean;
  subscriptions: (Omit<Subscription, "id" | "kind"> & { kind: SubscriptionKind })[];
  groups?: ImportSourceGroup[];
  loading?: PreviewLoadingState;
}
export type RemoteImport = { kind: "locations"; locations: string[] } | { kind: "preview"; preview: ImportPreview };
type ReadKind = ImportKind | "auto";
type ExpandedCompare = { scope: "preview" | "result"; key: string; mode: "diff" | "probe" };
type PreviewReadState = { kind: string; label: string; requestId: string; changedOnly: boolean };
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

function defaultImportKeys(preview: ImportPreview | null, changedOnly: boolean, includeDowngrades = false): string[] {
  if (!preview) return [];
  const available = preview.items.filter(item => !item.error);
  const nonDowngrades = available.filter(item => item.versionRelation !== "downgrade");
  const allowDowngradeByDefault = includeDowngrades || (!changedOnly && !preview.loading?.active && nonDowngrades.length === 0 && available.length === 1);
  const canSelect = (item: ImportItem) => {
    if (!allowDowngradeByDefault && item.versionRelation === "downgrade") return false;
    return !changedOnly || newer(item.version, item.installedVersion);
  };
  if (!preview.groups?.length) return available.filter(canSelect).map(item => item.key);

  const byId = new Map<string, ImportItem[]>();
  for (const item of available) {
    const matches = byId.get(item.id);
    if (matches) matches.push(item);
    else byId.set(item.id, [item]);
  }

  const selected: string[] = [];
  const chosenReplaces = new Map<string, ImportItem[]>();
  for (const candidates of byId.values()) {
    const preferred = candidates.length === 1 ? candidates : candidates.filter(item => item.matchesInstalledOrigin);
    if (preferred.length === 1 && canSelect(preferred[0])) {
      const winner = preferred[0];
      if (winner.replacesId) {
        const list = chosenReplaces.get(winner.replacesId);
        if (list) list.push(winner);
        else chosenReplaces.set(winner.replacesId, [winner]);
      } else {
        selected.push(winner.key);
      }
    }
  }
  for (const candidates of chosenReplaces.values()) {
    const preferred = candidates.length === 1 ? candidates : candidates.filter(item => item.matchesInstalledOrigin);
    if (preferred.length === 1) selected.push(preferred[0].key);
  }
  return selected;
}

function installedHealthLabel(summary?: InstalledSummary): { label: string; state: "available" | "review" | "unavailable" | "unchecked" } | null {
  if (!summary) return null;
  if (summary.sameCode) return { label: "代码一致", state: "unchecked" };
  if (summary.sourceInvalid) return { label: "当前已标无效", state: "unavailable" };
  if (summary.status === "failed" || summary.status === "incompatible") return { label: "当前运行失败", state: "unavailable" };
  if (summary.sourceCheck?.state === "available") {
    const latency = typeof summary.sourceCheck.durationMs === "number" ? ` · ${summary.sourceCheck.durationMs}ms` : "";
    return { label: `当前可用${latency}`, state: "available" };
  }
  if (summary.sourceCheck?.state === "unavailable") return { label: "当前抽查不可用", state: "unavailable" };
  return null;
}

function ImportProgressPanel({ task, onCancel }: { task: ActiveImport; onCancel: () => void }) {
  const panelRef = useRef<HTMLElement>(null);
  useEffect(() => {
    panelRef.current?.scrollIntoView({ block: "nearest" });
  }, [task.id]);
  const { total, completed, failed, currentName, progressReady, progressError, stopping, queued } = task;
  return <section ref={panelRef} className="hpp-import-progress" aria-label="导入进度">
    <div className="hpp-section-title"><h2 className="inline-flex items-center gap-2"><LoadingSpinner size={14}/>正在后台导入</h2><span>已处理 {completed} / {total}</span></div>
    <progress aria-label="插件导入进度" max={total} value={completed}/>
    <p className="hpp-muted">成功 {completed - failed} · 失败 {failed}{queued > 0 ? ` · 队列待处理 ${queued}` : ""}</p>
    <p className="hpp-muted">{stopping ? "正在取消…" : progressError ? `暂时无法读取进度 · ${progressError}` : currentName || "准备导入…"}</p>
    <div className="hpp-distribution-buttons"><Button size="sm" disabled={!progressReady || stopping} onClick={onCancel}>取消</Button></div>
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
  const {
    pluginImport: {
      enqueue,
      cancel,
      retryFailed,
      confirmDowngrade,
      dismissDowngrade,
      markRestored,
      discardTokenWhenIdle,
      activeKeys,
      outcomesForToken,
      running,
      result,
    },
  } = host;
  const [kind, setKind] = useState<ReadKind>("auto");
  const [location, setLocation] = useState(() => remoteImport?.kind === "locations" ? remoteImport.locations.join("\n") : "");
  const [code, setCode] = useState("");
  const [preview, setPreview] = useState<ImportPreview | null>(() => remoteImport?.kind === "preview" ? remoteImport.preview : null);
  const [selected, setSelected] = useState<string[]>(() => defaultImportKeys(preview, false));
  const [blockingWork, setBlockingWork] = useState<{ kind: string; label: string } | null>(null);
  const [previewRead, setPreviewRead] = useState<PreviewReadState | null>(null);
  const [savingSubKeys, setSavingSubKeys] = useState<Set<string>>(() => new Set());
  const [error, setError] = useState("");
  const blockingBusy = blockingWork !== null;
  const prePreviewReading = Boolean(previewRead && !preview);
  const [downgrade, setDowngrade] = useState(false), [installOnly, setInstallOnly] = useState(false);
  const [updates, setUpdates] = useState<UpdateStatus[]>([]);
  const [directoryFiles, setDirectoryFiles] = useState<{ name: string; location: string }[]>([]);
  const [expandedCompare, setExpandedCompare] = useState<ExpandedCompare | null>(null);
  const [quickChecks, setQuickChecks] = useState<Record<string, SourceCheck>>({});
  const [quickCheckingKey, setQuickCheckingKey] = useState<string | null>(null);
  const [quickRestoringKey, setQuickRestoringKey] = useState<string | null>(null);
  const [quickErrors, setQuickErrors] = useState<Record<string, string>>({});
  const token = useRef<string | null>(preview?.token ?? null);
  const mounted = useRef(false);
  const previewTitle = useRef<HTMLHeadingElement>(null);
  const resultsTitle = useRef<HTMLHeadingElement>(null);
  const focusedResult = useRef<string | null>(null);
  const previewRequestIdRef = useRef<string | null>(null);
  const previewStopModeRef = useRef<"stop" | "close" | "replace" | null>(null);
  const touchedKeysRef = useRef(new Set<string>());
  const touchedIdsRef = useRef(new Set<string>());
  const submittedKeysRef = useRef(new Set<string>());
  const manualUnselectAllRef = useRef(false);
  const activeKeysRef = useRef(activeKeys);
  activeKeysRef.current = activeKeys;
  const outcomesForTokenRef = useRef(outcomesForToken);
  outcomesForTokenRef.current = outcomesForToken;
  const discardTokenWhenIdleRef = useRef(discardTokenWhenIdle);
  discardTokenWhenIdleRef.current = discardTokenWhenIdle;
  useEffect(() => {
    if (preview?.token && previewTitle.current?.getClientRects().length) previewTitle.current.focus();
  }, [preview?.token]);
  useEffect(() => {
    if (!active || !importResultId || result?.id !== importResultId || focusedResult.current === importResultId) return;
    focusedResult.current = importResultId;
    resultsTitle.current?.focus();
  }, [active, importResultId, result?.id]);
  useEffect(() => {
    if (expandedCompare?.scope !== "result") return;
    const keys = result?.stage === "complete" ? result.downgrade?.keys : undefined;
    if (!keys?.includes(expandedCompare.key)) setExpandedCompare(null);
  }, [expandedCompare, result]);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      // StrictMode repeats effect setup when a received preview is already staged.
      queueMicrotask(() => {
        if (!mounted.current) {
          if (previewRequestIdRef.current) {
            previewStopModeRef.current = "close";
            void pluginCommand("cancel", { requestId: previewRequestIdRef.current }).catch(() => {});
            previewRequestIdRef.current = null;
          }
          if (token.current) discardTokenWhenIdleRef.current(token.current);
        }
      });
    };
  }, []);
  const resetSelectionTracking = () => {
    touchedKeysRef.current = new Set();
    touchedIdsRef.current = new Set();
    submittedKeysRef.current = new Set();
    manualUnselectAllRef.current = false;
  };
  const cancelActivePreviewRead = (mode: "stop" | "close" | "replace") => {
    const reqId = previewRequestIdRef.current;
    if (!reqId) return;
    previewStopModeRef.current = mode;
    void pluginCommand("cancel", { requestId: reqId }).catch(() => {});
  };
  const mergeProgressiveSelection = (
    prevSelected: string[],
    nextPreview: ImportPreview,
    changedOnly: boolean,
    succeededSet: Set<string>,
    activeSet: Set<string>,
  ): string[] => {
    const blocked = (item: ImportItem) =>
      !!item.error || submittedKeysRef.current.has(item.key) || succeededSet.has(item.key) || activeSet.has(item.key);
    const selectablePreview: ImportPreview = {
      ...nextPreview,
      items: nextPreview.items.filter(item => !blocked(item)),
    };
    const defaults = new Set(defaultImportKeys(selectablePreview, changedOnly));
    if (
      prevSelected.length === 0
      && touchedKeysRef.current.size === 0
      && touchedIdsRef.current.size === 0
      && !manualUnselectAllRef.current
    ) {
      return [...defaults];
    }
    const keptSet = new Set(prevSelected.filter(key => selectablePreview.items.some(item => item.key === key)));
    const isIdTouched = (item: ImportItem) =>
      touchedIdsRef.current.has(item.id) || Boolean(item.replacesId && touchedIdsRef.current.has(item.replacesId));
    const next: string[] = [];
    for (const item of selectablePreview.items) {
      if (manualUnselectAllRef.current || isIdTouched(item) || touchedKeysRef.current.has(item.key)) {
        if (keptSet.has(item.key)) next.push(item.key);
      } else if (defaults.has(item.key)) {
        next.push(item.key);
      }
    }
    return next;
  };
  const replacePreview = (next: ImportPreview | null, changedOnly = false) => {
    if (next === null && previewRequestIdRef.current) {
      cancelActivePreviewRead("close");
      previewRequestIdRef.current = null;
      setPreviewRead(null);
    }
    if (token.current && token.current !== next?.token) discardTokenWhenIdle(token.current);
    token.current = next?.token ?? null;
    resetSelectionTracking();
    setPreview(next);
    setSelected(defaultImportKeys(next, changedOnly));
    setDowngrade(false);
    setExpandedCompare(old => old?.scope === "preview" ? null : old);
  };
  const applyPreviewSnapshot = (next: ImportPreview, changedOnly: boolean) => {
    if (token.current && token.current !== next.token) discardTokenWhenIdle(token.current);
    token.current = next.token;
    const outcomes = outcomesForTokenRef.current(next.token);
    const succeededSet = new Set(
      Object.values(outcomes).filter(item => item.plugin && !item.plugin.error).map(item => item.key),
    );
    setPreview(next);
    setSelected(prev => mergeProgressiveSelection(prev, next, changedOnly, succeededSet, activeKeysRef.current));
  };
  const selectKind = (next: ReadKind) => {
    setKind(next);
    replacePreview(null);
    setDirectoryFiles([]);
    setError("");
    setUpdates([]);
  };
  const run = async (workKind: string, workLabel: string, work: () => Promise<void>) => {
    setBlockingWork({ kind: workKind, label: workLabel }); setError("");
    try { await work(); } catch (e) { setError(pluginError(e)); }
    finally { setBlockingWork(null); }
  };
  const startPreviewRead = async (
    workKind: string,
    workLabel: string,
    action: string,
    params: Record<string, unknown>,
    changedOnly = false,
  ) => {
    if (previewRequestIdRef.current) {
      cancelActivePreviewRead("replace");
    }
    if (token.current) {
      discardTokenWhenIdle(token.current);
      token.current = null;
    }
    resetSelectionTracking();
    setPreview(null);
    setSelected([]);
    setDowngrade(false);
    setExpandedCompare(old => old?.scope === "preview" ? null : old);
    setUpdates([]);
    setError("");

    const requestId = crypto.randomUUID();
    previewRequestIdRef.current = requestId;
    previewStopModeRef.current = null;
    setPreviewRead({ kind: workKind, label: workLabel, requestId, changedOnly });

    let pollActive = true;
    let pollTimer = 0;
    let revision: number | undefined;
    const poll = async () => {
      if (!pollActive || previewRequestIdRef.current !== requestId || !mounted.current) return;
      try {
        const snapshot = await pluginCommand<PreviewProgress | null>("distribution.preview.progress", {
          requestId,
          ...(revision !== undefined ? { revision } : {}),
        });
        if (!pollActive || previewRequestIdRef.current !== requestId || !mounted.current) return;
        if (snapshot && !snapshot.unchanged && snapshot.preview) {
          revision = snapshot.revision;
          applyPreviewSnapshot(snapshot.preview, changedOnly);
        }
      } catch {
        // The main preview command surfaces errors.
      }
      if (pollActive && previewRequestIdRef.current === requestId && mounted.current) {
        pollTimer = window.setTimeout(() => void poll(), 250);
      }
    };
    pollTimer = window.setTimeout(() => void poll(), 150);

    try {
      const finalPreview = await pluginCommand<ImportPreview>(action, {
        ...params,
        progressive: true,
        concurrency: Math.min(host.prefs.sourceCheckConcurrency, 8),
        requestId,
      });
      if (!mounted.current || previewRequestIdRef.current !== requestId) {
        if (finalPreview.token !== token.current) discardTokenWhenIdleRef.current(finalPreview.token);
        return;
      }
      previewRequestIdRef.current = null;
      setPreviewRead(null);
      applyPreviewSnapshot(finalPreview, changedOnly);
    } catch (e) {
      if (previewRequestIdRef.current !== requestId) return;
      previewRequestIdRef.current = null;
      setPreviewRead(null);
      if ((e as { code?: string } | null)?.code === "CANCELLED") {
        if (previewStopModeRef.current === "stop") {
          setPreview(old => old ? { ...old, loading: undefined } : old);
        }
      } else {
        setError(pluginError(e));
        setPreview(old => old ? { ...old, loading: undefined } : old);
      }
    } finally {
      pollActive = false;
      window.clearTimeout(pollTimer);
    }
  };
  const stopPreviewRead = () => {
    cancelActivePreviewRead("stop");
  };
  const read = (workKind: string, input: { locations: string[] } | { content: string }) => {
    if ("locations" in input && !input.locations.length) return Promise.resolve();
    return startPreviewRead(workKind, "正在读取插件…", "distribution.preview", { kind, ...input }, false);
  };
  const installedById = new Map(plugins.map(p => [p.meta.id, p]));
  const tokenOutcomes = outcomesForToken(preview?.token);
  const succeededKeys = new Set(
    Object.values(tokenOutcomes).filter(item => item.plugin && !item.plugin.error).map(item => item.key),
  );
  const available = preview?.items.filter(item => !item.error) ?? [];
  const downgradeKeySet = new Set(available.filter(item => item.versionRelation === "downgrade").map(item => item.key));
  const selectedDowngrades = selected.filter(key => downgradeKeySet.has(key));
  const markSubmitted = (itemsToSubmit: ImportItem[]) => {
    for (const item of itemsToSubmit) {
      submittedKeysRef.current.add(item.key);
      touchedKeysRef.current.add(item.key);
      if (item.id) touchedIdsRef.current.add(item.id);
      if (item.replacesId) touchedIdsRef.current.add(item.replacesId);
    }
    const removeSet = new Set(itemsToSubmit.map(item => item.key));
    setSelected(old => old.filter(key => !removeSet.has(key)));
  };
  const applySingle = (item: ImportItem) => {
    if (!preview || item.error || activeKeys.has(item.key)) return;
    if (!enqueue({
      token: preview.token,
      selected: [item.key],
      allowDowngrade: false,
      allowDowngradeKeys: [],
      installOnly,
      keepPreview: true,
    })) return;
    markSubmitted([item]);
    setError("");
  };
  const apply = () => {
    if (!preview || !selected.length) return;
    const keepOpen = Boolean(preview.loading?.active || previewRead);
    if (!enqueue({
      token: preview.token,
      selected,
      allowDowngrade: false,
      allowDowngradeKeys: downgrade ? selectedDowngrades : [],
      installOnly,
      keepPreview: keepOpen,
    })) return;
    if (keepOpen) {
      const selectedSet = new Set(selected);
      markSubmitted(preview.items.filter(item => selectedSet.has(item.key)));
      setError("");
    } else {
      // The background import now owns the preview token.
      token.current = null;
      replacePreview(null);
      setError("");
      setUpdates([]);
    }
  };
  const saveSubscriptions = async (saveKey: string, previewToken: string, locations: string[]) => {
    setSavingSubKeys(old => { const next = new Set(old); next.add(saveKey); return next; });
    setError("");
    try {
      await request("subscriptions.save", { token: previewToken, locations });
      await host.refreshUpdates();
    } catch (e) {
      if ((e as { code?: string } | null)?.code !== "CANCELLED") setError(pluginError(e));
    } finally {
      setSavingSubKeys(old => { const next = new Set(old); next.delete(saveKey); return next; });
    }
  };
  const toggleCompare = (scope: "preview" | "result", key: string, mode: "diff" | "probe") => {
    setExpandedCompare(old => old && old.scope === scope && old.key === key && old.mode === mode ? null : { scope, key, mode });
  };
  const handleQuickCheck = async (outcomeKey: string, pluginId: string, revision: string) => {
    if (blockingBusy || quickCheckingKey || quickRestoringKey) return;
    const stateKey = `${outcomeKey}:${revision}`;
    setQuickCheckingKey(outcomeKey);
    setQuickErrors(old => { const next = { ...old }; delete next[stateKey]; return next; });
    try {
      const res = await request<{ revision: string; check: SourceCheck }>("source.check", {
        id: pluginId,
        timeoutSec: host.prefs.sourceCheckTimeoutSec,
      });
      setQuickChecks(old => ({ ...old, [stateKey]: res.check }));
      await reload();
    } catch (e) {
      if ((e as { code?: string } | null)?.code !== "CANCELLED") {
        setQuickErrors(old => ({ ...old, [stateKey]: pluginError(e) }));
      }
    } finally {
      setQuickCheckingKey(null);
    }
  };
  const handleQuickRestore = async (outcomeKey: string, pluginId: string, revision: string) => {
    if (blockingBusy || quickCheckingKey || quickRestoringKey) return;
    const stateKey = `${outcomeKey}:${revision}`;
    setQuickRestoringKey(outcomeKey);
    setQuickErrors(old => { const next = { ...old }; delete next[stateKey]; return next; });
    try {
      const restored = await request<InstalledPlugin>("restore", { id: pluginId });
      markRestored(outcomeKey, restored);
      await reload();
    } catch (e) {
      if ((e as { code?: string } | null)?.code !== "CANCELLED") {
        setQuickErrors(old => ({ ...old, [stateKey]: pluginError(e) }));
      }
    } finally {
      setQuickRestoringKey(null);
    }
  };
  const locations = [...new Set(location.split(/\r?\n/).map(line => line.trim()).filter(Boolean))];
  const subscriptions = preview?.subscriptions.map(subscription => {
    const url = new URL(subscription.location);
    url.hash = "";
    const saved = host.updates.subscriptions.some(s => s.location === url.href && s.kind === subscription.kind);
    return { ...subscription, saved };
  }) ?? [];
  const unsavedLocations = subscriptions.filter(subscription => !subscription.saved).map(subscription => subscription.location);
  const selectedKeys = new Set(selected);
  const selectablePreview = preview
    ? {
        ...preview,
        items: preview.items.filter(
          item => !item.error && !activeKeys.has(item.key) && !succeededKeys.has(item.key),
        ),
      }
    : null;
  const allKeys = defaultImportKeys(selectablePreview, false, true);
  const rowsByGroup = new Map<string | undefined, ImportItem[]>();
  for (const item of preview?.items ?? []) {
    const rows = rowsByGroup.get(item.groupId);
    if (rows) rows.push(item);
    else rowsByGroup.set(item.groupId, [item]);
  }
  const toggleItem = (item: ImportItem, checked: boolean) => {
    touchedKeysRef.current.add(item.key);
    if (item.id) touchedIdsRef.current.add(item.id);
    if (item.replacesId) touchedIdsRef.current.add(item.replacesId);
    if (!checked) {
      setSelected(old => old.filter(key => key !== item.key));
      return;
    }
    manualUnselectAllRef.current = false;
    const sameIdKeys = new Set(preview?.groups?.length
      ? preview.items.filter(candidate =>
        candidate.id === item.id || (Boolean(item.replacesId) && candidate.replacesId === item.replacesId)
      ).map(candidate => candidate.key)
      : []);
    setSelected(old => [...old.filter(key => !sameIdKeys.has(key)), item.key]);
  };
  const renderItem = (item: ImportItem, index: number) => {
    const itemId = `${listId}-${index}-${item.key}`;
    const livePlugin = (item.id ? installedById.get(item.id) : undefined)
      ?? (item.replacesId ? installedById.get(item.replacesId) : undefined);
    const effectiveInstalledVersion = livePlugin?.meta.version ?? item.installedVersion;
    const effectiveRelation: VersionRelation | undefined = item.error
      ? item.versionRelation
      : livePlugin && item.version
        ? (newer(item.version, livePlugin.meta.version)
            ? "upgrade"
            : newer(livePlugin.meta.version, item.version)
              ? "downgrade"
              : "same")
        : item.versionRelation;
    const isItemActive = activeKeys.has(item.key);
    const isItemImported = succeededKeys.has(item.key);
    const showQuickAdd = Boolean(
      preview && !item.error && !preview.updatesOnly && (preview.groups?.length || preview.loading?.active) && effectiveRelation !== "downgrade",
    );
    const health = effectiveRelation === "downgrade" ? installedHealthLabel(item.installedSummary) : null;
    const compareOpen = expandedCompare?.scope === "preview" && expandedCompare.key === item.key && !!preview;
    return <div key={item.key} className="hpp-distribution-item-wrap">
      <div className="hpp-distribution-item flex items-start gap-2.5">
        <Checkbox id={itemId} size="sm" theme={theme} ariaLabel={`选择 ${item.name}`} checked={selectedKeys.has(item.key)} disabled={blockingBusy || !!item.error || isItemActive || isItemImported} onChange={checked => toggleItem(item, checked)} />
        <label htmlFor={itemId} className="min-w-0 flex-1 cursor-pointer">
          <div className="hpp-distribution-item-title">
            <strong>{item.name}</strong>
            {effectiveRelation === "downgrade" && <span className="source-check-label" data-state="review">更低版本</span>}
            {effectiveRelation === "upgrade" && <span className="source-check-label" data-state="available">可升级</span>}
            {effectiveRelation === "same" && <span className="source-check-label" data-state="unchecked">同版本</span>}
            {health && <span className="source-check-label" data-state={health.state}>{health.label}</span>}
          </div>
          {item.kind && <small>{importKinds.find(option => option.kind === item.kind)?.label}</small>}
          {item.id && <small>{item.id} {item.version && `· v${item.version}`}{effectiveInstalledVersion && ` · 已安装 v${effectiveInstalledVersion}`}</small>}
          {item.description && <small>{item.description}</small>}{item.source && item.source !== item.name && <small>{item.source}</small>}{item.error && <small className="hpp-danger">{item.error.message}</small>}
        </label>
        {preview && !item.error && (effectiveInstalledVersion || showQuickAdd) && (
          <div className="hpp-distribution-item-actions">
            {showQuickAdd && (isItemActive ? (
              <Button size="sm" loading disabled>导入中</Button>
            ) : isItemImported ? (
              <span className="source-check-label" data-state="available">已添加</span>
            ) : (
              <Button size="sm" disabled={blockingBusy} aria-label={`${effectiveRelation === "upgrade" ? "更新" : "添加"} ${item.name}`} onClick={() => applySingle(item)}>
                {effectiveRelation === "upgrade" ? "更新" : "添加"}
              </Button>
            ))}
            {effectiveInstalledVersion && (
              <Button size="sm" disabled={blockingBusy} onClick={() => toggleCompare("preview", item.key, "diff")}>对比差异</Button>
            )}
            {effectiveInstalledVersion && effectiveRelation === "downgrade" && (
              <Button size="sm" disabled={blockingBusy} onClick={() => toggleCompare("preview", item.key, "probe")}>隔离试测</Button>
            )}
          </div>
        )}
      </div>
      {compareOpen && preview && (
        <ImportComparePanel
          token={preview.token}
          itemKey={item.key}
          name={item.name}
          candidateVersion={item.version}
          installedVersion={effectiveInstalledVersion}
          installedSummary={item.installedSummary}
          initialMode={expandedCompare.mode}
          busy={blockingBusy}
          onInstalledChecked={reload}
          onClose={() => setExpandedCompare(null)}
        />
      )}
    </div>;
  };
  const previewKinds = importKinds.filter(option => preview?.items.some(item => item.kind === option.kind));
  const canPickDirectory = platform === "android" && kind !== "tvbox" && kind !== "m3u";
  const downgradeKeys = new Set(result?.stage === "complete" ? result.downgrade?.keys ?? [] : []);
  const dismissedSet = new Set(result?.stage === "complete" ? result.dismissedDowngrades : []);
  const pendingDowngrades = result?.stage === "complete"
    ? result.items.filter(item => downgradeKeys.has(item.key))
    : [];
  const otherOutcomes = result?.stage === "complete"
    ? result.items.filter(item => !downgradeKeys.has(item.key))
    : [];

  return <div className="plugin-distribution-grid">
    {active && running && <ImportProgressPanel key={running.id} task={running} onCancel={cancel}/>}
    <section className="hpp-import"><h2><ILink size={18}/>读取来源</h2>
      <label className="hpp-read-kind">来源类型
        <GlassNativeSelect className="settings-select" value={kind} disabled={blockingBusy} onChange={event => {
          const next = importKinds.find(option => option.kind === event.target.value);
          if (next) selectKind(next.kind);
        }}>{importKinds.map(option => <option key={option.kind} value={option.kind}>{option.label}</option>)}</GlassNativeSelect>
      </label>
      <form className="hpp-distribution-location" onSubmit={e => {
        e.preventDefault();
        if (locations.length && !blockingBusy) void read("location", { locations });
      }}>
        <textarea aria-label="来源地址" placeholder="每行一个网址、GitHub 仓库（如 owner/repo）、本地路径或分享链接" rows={3} spellCheck={false}
          value={location} onChange={e => setLocation(e.target.value)}
          data-tv-fill-blocked={blockingBusy || prePreviewReading || undefined} />
        <Button size="sm" type="submit" loading={previewRead?.kind === "location" && !preview} disabled={blockingBusy || !locations.length}>读取</Button>
      </form>
      {(blockingBusy || prePreviewReading) && <Button size="sm" onClick={() => { if (prePreviewReading) stopPreviewRead(); else request.cancelAll(); }}>取消</Button>}
    </section>
    <section className="plugin-local-import"><h2><IFileText size={18}/>本地文件</h2><div className="hpp-distribution-buttons">
        <Button variant="primary" size="sm" loading={blockingWork?.kind === "file" || (previewRead?.kind === "file" && !preview)} disabled={blockingBusy} onClick={() => void run("file", "正在读取插件…", async () => {
          const picked = await invoke<string[]>("pick_plugin_files", { kind: kind === "auto" ? null : kind });
          if (picked.length) void read("file", { locations: picked });
        })}>读取文件</Button>
        {canPickDirectory && <Button size="sm" loading={blockingWork?.kind === "directory"} disabled={blockingBusy} onClick={() => void run("directory", "正在读取目录…", async () => {
          setDirectoryFiles(await invoke<{ name: string; location: string }[]>("pick_plugin_directory"));
        })}>选择列表所在目录</Button>}
      </div>
      {canPickDirectory && directoryFiles.length > 0 && <div
        className="hpp-distribution-buttons"
        aria-label="目录中的列表文件"
      >
        {directoryFiles.map(file => <Button size="sm" key={file.location} loading={previewRead?.kind === `dir:${file.location}` && !preview} disabled={blockingBusy} onClick={() => {
          void read(`dir:${file.location}`, { locations: [file.location] });
          setDirectoryFiles([]);
        }}>{file.name}</Button>)}
        <Button size="sm" disabled={blockingBusy} onClick={() => setDirectoryFiles([])}>关闭目录</Button>
      </div>}
      <details><summary data-tv-remote-confirm>粘贴内容<IChevronDown size={16}/></summary>
        <textarea aria-label="来源内容" placeholder="粘贴插件代码、配置、规则或分享链接" spellCheck={false} value={code} onChange={e => setCode(e.target.value)} />
        <Button size="sm" loading={previewRead?.kind === "content" && !preview} disabled={blockingBusy || !code.trim()} onClick={() => void read("content", { content: code.trim() })}>读取</Button>
      </details>
    </section>
    {blockingWork && <LoadingStatus>{blockingWork.label}</LoadingStatus>}
    {prePreviewReading && <LoadingStatus>{previewRead!.label}</LoadingStatus>}
    {error && <div className="hpp-error" role="alert">{error}</div>}
    {preview && <section className="hpp-distribution-preview" aria-label="读取预览"><div className="hpp-section-title"><h2 ref={previewTitle} tabIndex={-1}>{preview.name}</h2><span>{preview.items.length} 个条目</span></div>
      {preview.loading?.active && (
        <div className="hpp-preview-streaming" role="status">
          <div className="hpp-preview-streaming-head">
            <span className="inline-flex items-center gap-2">
              <LoadingSpinner size={14} />
              正在逐步读取（{preview.loading.completedSources} / {preview.loading.totalSources}）
            </span>
            <Button size="sm" onClick={stopPreviewRead}>停止读取</Button>
          </div>
          {preview.loading.totalSources > 0 && (
            <progress aria-label="集合读取进度" max={preview.loading.totalSources} value={preview.loading.completedSources} />
          )}
        </div>
      )}
      {previewKinds.length > 0 && kind === "auto" && <p className="hpp-muted">已识别为 {previewKinds.map(option => option.label).join("、")}</p>}
      {preview.description && <p className="hpp-muted">{preview.description}</p>}
      <div className="hpp-distribution-preview-actions">
        <div className="hpp-distribution-buttons"><Button variant="primary" size="sm" disabled={blockingBusy || !selected.length} onClick={apply}>{preview.updatesOnly ? "更新所选" : "导入所选"}（{selected.length}）</Button><Button size="sm" disabled={blockingBusy} onClick={() => replacePreview(null)}>关闭</Button></div>
        {subscriptions.length > 0 && <div className="hpp-distribution-buttons">
          {unsavedLocations.length > 1 && <Button size="sm" loading={savingSubKeys.has("save-subs")} disabled={blockingBusy || savingSubKeys.has("save-subs")} onClick={() => void saveSubscriptions("save-subs", preview.token, unsavedLocations)}>全部订阅（{unsavedLocations.length}）</Button>}
          {subscriptions.map(subscription => {
            const subKey = `save-sub:${subscription.location}`;
            return <Button size="sm" key={subscription.location} loading={savingSubKeys.has(subKey)} disabled={blockingBusy || savingSubKeys.has(subKey) || subscription.saved}
              onClick={() => void saveSubscriptions(subKey, preview.token, [subscription.location])}>
              {subscription.saved ? "已订阅" : "订阅"} · {subscription.name}
            </Button>;
          })}
        </div>}
        {!preview.updatesOnly && available.length > 0 && <div className="hpp-distribution-buttons">
          {selectedDowngrades.length > 0 && (
            <Checkbox size="sm" theme={theme} className="hpp-check" ariaLabel="允许导入更低版本" label={`确认降级覆盖所选更低版本（${selectedDowngrades.length}）`} checked={downgrade} disabled={blockingBusy} onChange={setDowngrade} />
          )}
          <Checkbox size="sm" theme={theme} className="hpp-check" ariaLabel="仅安装，暂不启用" label="仅安装，暂不启用" checked={installOnly} disabled={blockingBusy} onChange={setInstallOnly} />
        </div>}
        {allKeys.length > 0 && <Checkbox size="sm" theme={theme} className="hpp-check" ariaLabel="全选可导入条目" label="全选可导入条目" disabled={blockingBusy} checked={allKeys.every(key => selectedKeys.has(key))} onChange={checked => {
          manualUnselectAllRef.current = !checked;
          if (checked) {
            touchedKeysRef.current = new Set();
            touchedIdsRef.current = new Set();
            setSelected(allKeys);
          } else {
            setSelected([]);
          }
        }} />}
      </div>
      <div className="hpp-distribution-items">
        {rowsByGroup.get(undefined)?.map(renderItem)}
        {preview.groups?.map(group => <fieldset className="hpp-distribution-group" key={group.id}>
          <legend>{group.name}</legend>
          {group.location !== group.name && <small className="hpp-muted">{group.location}</small>}
          {rowsByGroup.get(group.id)?.map(renderItem)}
        </fieldset>)}
      </div>
    </section>}
    {result && <section className="hpp-distribution-results" aria-label="插件导入结果">
      <div className="hpp-section-title"><h3 ref={resultsTitle} tabIndex={-1}>导入结果</h3>
        {result.stage === "complete" && (result.retry || result.installed.length > 0) && <div className="hpp-distribution-buttons">
          {result.retry && <Button variant="primary" size="sm" onClick={retryFailed}>重试（{result.retry.selected.length}）</Button>}
          {result.installed.length > 0 && <Button size="sm" onClick={onViewInstalled}>已安装</Button>}
        </div>}
      </div>
      {result.stage === "failed" ? <p className="hpp-danger">{result.message}</p> : <>
        {result.retryError && <p className="hpp-danger" role="alert">{result.retryError}</p>}
        {pendingDowngrades.length > 0 && result.downgrade && (
          <div className="hpp-downgrade-pending">
            <div className="hpp-downgrade-pending-head">
              <strong>需确认降级（{pendingDowngrades.length}）</strong>
              {pendingDowngrades.length >= 2 && (
                <Button variant="primary" size="sm" disabled={blockingBusy || !!running} onClick={() => confirmDowngrade(result.downgrade!.keys)}>
                  全部确认降级（{pendingDowngrades.length}）
                </Button>
              )}
            </div>
            {pendingDowngrades.map(item => {
              const compareOpen = expandedCompare?.scope === "result" && expandedCompare.key === item.key;
              return (
                <div key={item.key} className="hpp-downgrade-row">
                  <div className="hpp-downgrade-row-main">
                    <div>
                      <strong>{item.name || item.id || "插件"}</strong>
                      <span className="hpp-muted">
                        {item.version ? ` v${item.version}` : ""}
                        {item.previousVersion ? ` 低于已安装 v${item.previousVersion}` : " · 低于当前已安装版本"}
                      </span>
                    </div>
                    <div className="hpp-distribution-buttons">
                      <Button size="sm" disabled={blockingBusy || !!running} onClick={() => toggleCompare("result", item.key, "diff")}>对比差异</Button>
                      <Button size="sm" disabled={blockingBusy || !!running} onClick={() => toggleCompare("result", item.key, "probe")}>隔离试测</Button>
                      <Button variant="primary" size="sm" disabled={blockingBusy || !!running} onClick={() => confirmDowngrade([item.key])}>确认降级覆盖</Button>
                      <Button size="sm" disabled={blockingBusy || !!running} onClick={() => dismissDowngrade([item.key])}>保留当前版本</Button>
                    </div>
                  </div>
                  {compareOpen && (
                    <ImportComparePanel
                      token={result.downgrade!.token}
                      itemKey={item.key}
                      name={item.name || item.id}
                      candidateVersion={item.version}
                      installedVersion={item.previousVersion}
                      initialMode={expandedCompare.mode}
                      busy={blockingBusy || !!running}
                      onConfirmDowngrade={() => confirmDowngrade([item.key])}
                      onDismiss={() => dismissDowngrade([item.key])}
                      onInstalledChecked={reload}
                      onClose={() => setExpandedCompare(null)}
                    />
                  )}
                </div>
              );
            })}
          </div>
        )}
        {otherOutcomes.map(item => {
          const displayName = item.plugin?.meta.name || item.name || item.id || "文件";
          if (item.restoredToVersion) {
            return <p key={item.key} className="hpp-muted">{displayName} · 已回退到 v{item.restoredToVersion}</p>;
          }
          if (item.downgradeBlocked && dismissedSet.has(item.key)) {
            return <p key={item.key} className="hpp-muted">{displayName} · 已保留原版本{item.previousVersion ? ` v${item.previousVersion}` : ""}</p>;
          }
          if (item.error) {
            return <p key={item.key} className="hpp-danger">{displayName} · {item.error.message}</p>;
          }
          if (item.plugin?.error) {
            const stateKey = `${item.key}:${item.plugin.revision}`;
            return <div key={item.key} className="hpp-outcome-with-actions">
              <p className="hpp-danger">{displayName} · 已安装，初始化失败：{item.plugin.error.message}</p>
              {item.plugin.canRestore && item.previousVersion && (
                <div className="hpp-distribution-buttons">
                  <Button size="sm" loading={quickRestoringKey === item.key} disabled={blockingBusy || !!running || !!quickCheckingKey}
                    onClick={() => void handleQuickRestore(item.key, item.plugin!.meta.id, item.plugin!.revision)}>
                    回退到 v{item.previousVersion}
                  </Button>
                </div>
              )}
              {quickErrors[stateKey] && <p className="hpp-danger" role="alert">{quickErrors[stateKey]}</p>}
            </div>;
          }
          const isDowngraded = Boolean(item.plugin && item.previousVersion && newer(item.previousVersion, item.plugin.meta.version));
          if (!isDowngraded || !item.plugin) {
            return <p key={item.key} className="hpp-muted">
              {displayName} · {item.plugin?.enabled ? "已安装并启用" : "已安装，未启用"}
            </p>;
          }
          const stateKey = `${item.key}:${item.plugin.revision}`;
          const quickCheck = quickChecks[stateKey];
          return <div key={item.key} className="hpp-outcome-with-actions">
            <div className="hpp-downgrade-row-main">
              <p className="hpp-muted">
                {displayName} · 已降级覆盖 v{item.previousVersion} → v{item.plugin.meta.version}（{item.plugin.enabled ? "已启用" : "未启用"}）
              </p>
              <div className="hpp-distribution-buttons">
                {quickCheck && <SourceCheckLabel check={quickCheck} />}
                {item.plugin.enabled && item.plugin.meta.kind !== "resolver" && (
                  <Button size="sm" loading={quickCheckingKey === item.key} disabled={blockingBusy || !!running || !!quickRestoringKey}
                    onClick={() => void handleQuickCheck(item.key, item.plugin!.meta.id, item.plugin!.revision)}>
                    立即抽查
                  </Button>
                )}
                {item.plugin.canRestore && (
                  <Button size="sm" loading={quickRestoringKey === item.key} disabled={blockingBusy || !!running || !!quickCheckingKey}
                    onClick={() => void handleQuickRestore(item.key, item.plugin!.meta.id, item.plugin!.revision)}>
                    回退到 v{item.previousVersion}
                  </Button>
                )}
              </div>
            </div>
            {quickErrors[stateKey] && <p className="hpp-danger" role="alert">{quickErrors[stateKey]}</p>}
          </div>;
        })}
      </>}
    </section>}
    {!!updates.length && <section className="hpp-distribution-results" aria-label="插件更新检查结果"><h3>更新检查</h3>{updates.map((item, i) => <p className={item.status === "failed" ? "hpp-danger" : "hpp-muted"} key={item.id + i}>
      {plugins.find(p => p.meta.id === item.id)?.meta.name || item.id} · {item.error?.message || (item.status === "available" ? "有新版本，可在上方选择安装" : item.status === "noSource" ? "没有更新地址" : "已是最新版本")}
    </p>)}</section>}
    <section className="hpp-subscriptions" aria-label="插件订阅"><div className="hpp-section-title"><h2><IList size={18}/>插件订阅</h2><span>{host.updates.subscriptions.length} 个列表</span></div>
      {host.updates.subscriptions.length ? host.updates.subscriptions.map(subscription => <div className="hpp-subscription" key={subscription.id}><div><strong>{subscription.name}</strong><small>{subscription.location}</small>{subscription.description && <p>{subscription.description}</p>}</div>
        <Button size="sm" loading={previewRead?.kind === `refresh-sub:${subscription.id}` && !preview} disabled={blockingBusy} onClick={() => { setUpdates([]); void startPreviewRead(`refresh-sub:${subscription.id}`, "正在刷新订阅…", "subscriptions.refresh", { id: subscription.id }, true); }}>刷新订阅 · {subscription.name}</Button>
        <Button size="sm" loading={blockingWork?.kind === `remove-sub:${subscription.id}`} disabled={blockingBusy} onClick={() => void run(`remove-sub:${subscription.id}`, "正在取消订阅…", async () => { await request("subscriptions.remove", { id: subscription.id }); await host.refreshUpdates(); })}>取消订阅 · {subscription.name}</Button></div>) : <p className="hpp-muted">远程来源列表可在导入预览中保存为订阅。</p>}
    </section>
    <section className="hpp-update-queue" aria-label="插件更新队列"><div className="hpp-section-title"><h2><IRefresh size={18}/>插件更新</h2>
        <Button size="sm" loading={host.pluginUpdates.running?.actionKey === "updates:distribution-check"} disabled={blockingBusy || Boolean(host.pluginUpdates.running) || !plugins.length} onClick={() => void host.pluginUpdates.check<ImportPreview>(plugins.map(p => p.meta.id), "distribution", "updates:distribution-check", {
          keepPreview: true,
          onPreview: (nextPreview, statuses) => {
            if (!mounted.current) return false;
            setUpdates(statuses);
            if (nextPreview.items.length) {
              replacePreview(nextPreview);
              return true;
            }
            replacePreview(null);
            return false;
          },
        })}>检查更新</Button>
    </div>
    {host.pluginUpdates.running && <div className="hpp-subscription" role="status">
      <div className="inline-flex items-center gap-2">
        <LoadingSpinner size={13}/>
        <strong>{host.pluginUpdates.running.kind === "check" ? "正在后台检查更新" : "正在后台安装更新"} {host.pluginUpdates.running.completed} / {host.pluginUpdates.running.total}</strong>
        {host.pluginUpdates.running.currentName && <small>{host.pluginUpdates.running.currentName}</small>}
      </div>
      <Button size="sm" disabled={host.pluginUpdates.running.stopping} onClick={host.pluginUpdates.cancel}>
        {host.pluginUpdates.running.stopping ? "取消中" : "取消"}
      </Button>
    </div>}
    {host.updates.items.map(item => <div className="hpp-subscription" key={item.id}><div><strong>{item.name} · v{item.version}</strong><small>{item.error?.message || ({available:"有新版本",deferred:"等待播放结束后安装",installed:"已更新",current:"已是此版本或更高版本",failed:"更新失败，可重新检查或恢复上一版本"})[item.status]}</small></div>
      {["available","deferred"].includes(item.status)&&<Button size="sm" loading={host.pluginUpdates.running?.actionKey === `updates:install:${item.id}`} disabled={blockingBusy || Boolean(host.pluginUpdates.running)} onClick={() => void host.pluginUpdates.install([item.id], "distribution", `updates:install:${item.id}`, { deferPlaying: item.status !== "deferred" }).then(ok => { if (ok && mounted.current && preview?.updatesOnly) replacePreview(null); })}>安装更新 · {item.name}</Button>}
      <Button size="sm" loading={blockingWork?.kind === `update-dismiss:${item.id}`} disabled={blockingBusy} onClick={() => void run(`update-dismiss:${item.id}`, "正在忽略更新…", async () => { await request("updates.dismiss", { id: item.id }); host.pluginUpdates.forgetDeferred(item.id); await host.refreshUpdates(); })}>忽略更新 · {item.name}</Button>
    </div>)}</section>
  </div>;
}
