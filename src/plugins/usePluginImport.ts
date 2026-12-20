import { useCallback, useRef, useState } from "react";
import { pluginCommand, pluginError, type InstalledPlugin } from "./client";
import type { PluginFailure } from "./protocol";
import { usePluginRequests } from "./usePluginRequests";

type ImportSelection = {
  token: string;
  selected: string[];
  allowDowngrade: boolean;
  allowDowngradeKeys?: string[];
  installOnly: boolean;
  preserveUnselected?: boolean;
  keepPreview?: boolean;
};
export type ImportOutcome = {
  key: string;
  id: string;
  name: string;
  plugin: InstalledPlugin | null;
  error: PluginFailure | null;
  version?: string;
  previousVersion?: string;
  downgradeBlocked?: boolean;
  restoredToVersion?: string;
  replacedId?: string;
};
export type ImportDowngradePending = { token: string; keys: string[]; installOnly: boolean };
type ImportReport = { items: ImportOutcome[]; retry?: ImportSelection; downgrade?: ImportDowngradePending };
type ImportProgressSnapshot = {
  total: number;
  completed: number;
  failed: number;
  currentName: string;
  installed?: InstalledPlugin[];
  installedTotal: number;
  replacedIds?: string[];
  replacedTotal: number;
};
export type ActiveImport = {
  stage: "running";
  id: string;
  total: number;
  completed: number;
  failed: number;
  currentName: string;
  progressReady: boolean;
  progressError: string;
  stopping: boolean;
  queued: number;
};
export type CompletedImport = {
  stage: "complete";
  id: string;
  items: ImportOutcome[];
  installed: InstalledPlugin[];
  succeeded: number;
  failed: number;
  cancelled: number;
  downgradePending: number;
  dismissedDowngrades: string[];
  retry?: ImportSelection;
  downgrade?: ImportDowngradePending;
  retryError?: string;
};
export type ImportResult = CompletedImport | { stage: "failed"; id: string; message: string };
type ImportMode = "start" | "retry" | "downgrade" | "append";

export function usePluginImport(publishInstalled: (plugins: InstalledPlugin[], removedIds?: string[]) => void, concurrency = 8) {
  const request = usePluginRequests();
  const active = useRef(false);
  const stoppingRef = useRef(false);
  const queueRef = useRef<ImportSelection[]>([]);
  const activeKeysRef = useRef(new Set<string>());
  const runningTokenRef = useRef<string | null>(null);
  const lastSourceTokenRef = useRef<string | null>(null);
  const deferredDiscardsRef = useRef(new Set<string>());
  const totalRef = useRef(0);
  const runIdRef = useRef<string | null>(null);
  const [task, setTask] = useState<ActiveImport | ImportResult | null>(null);
  const [activeKeys, setActiveKeys] = useState<Set<string>>(() => new Set());
  const [tokenOutcomes, setTokenOutcomes] = useState<Record<string, Record<string, ImportOutcome>>>({});

  const syncActiveKeys = () => {
    setActiveKeys(new Set(activeKeysRef.current));
  };

  const isTokenReferenced = (tok: string) =>
    runningTokenRef.current === tok || queueRef.current.some(item => item.token === tok);

  const flushDeferredDiscards = useCallback(() => {
    for (const tok of [...deferredDiscardsRef.current]) {
      if (!isTokenReferenced(tok)) {
        deferredDiscardsRef.current.delete(tok);
        void pluginCommand("distribution.discard", { token: tok }).catch(() => {});
      }
    }
  }, []);

  const discardTokenWhenIdle = useCallback((tok: string | null | undefined) => {
    if (!tok) return;
    if (isTokenReferenced(tok)) {
      deferredDiscardsRef.current.add(tok);
      return;
    }
    void pluginCommand("distribution.discard", { token: tok }).catch(() => {});
  }, []);

  const normalizeDowngrade = (
    next: ImportDowngradePending | undefined,
    dismissed: Set<string>,
  ): ImportDowngradePending | undefined => {
    if (!next) return undefined;
    const keys = next.keys.filter(key => !dismissed.has(key));
    if (!keys.length) {
      void pluginCommand("distribution.discard", { token: next.token }).catch(() => {});
      return undefined;
    }
    return { ...next, keys };
  };

  const recordTokenOutcomes = (sourceToken: string | null, items: ImportOutcome[]) => {
    if (!sourceToken || !items.length) return;
    setTokenOutcomes(previous => {
      const existing = previous[sourceToken] ?? {};
      const next = { ...existing };
      for (const item of items) next[item.key] = item;
      return { ...previous, [sourceToken]: next };
    });
  };

  const runBatch = async (
    initialSelection: ImportSelection,
    runId: string,
    initialPrevious?: CompletedImport,
    initialMode: ImportMode = "start",
  ) => {
    let selection: ImportSelection | undefined = initialSelection;
    let previous: CompletedImport | undefined = initialPrevious;
    let mode: ImportMode = initialMode;
    let offsetCompleted = 0;
    let offsetFailed = 0;

    try {
      while (selection) {
        const currentSelection = selection;
        const applyRequestId = crypto.randomUUID();
        runningTokenRef.current = currentSelection.token;
        let live = true;
        let timer = 0;
        let installedOffset = 0;
        let replacedOffset = 0;

        const poll = async () => {
          try {
            const next = await pluginCommand<ImportProgressSnapshot | null>("distribution.progress", {
              requestId: applyRequestId,
              installedOffset,
              replacedOffset,
            });
            if (live && next) {
              if (next.installed?.length || next.replacedIds?.length) {
                publishInstalled(next.installed ?? [], next.replacedIds ?? []);
              }
              installedOffset = next.installedTotal;
              replacedOffset = next.replacedTotal;
              setTask(old =>
                old?.stage === "running" && old.id === runId
                  ? {
                      ...old,
                      total: totalRef.current,
                      completed: offsetCompleted + next.completed,
                      failed: offsetFailed + next.failed,
                      currentName: next.currentName || old.currentName,
                      progressReady: true,
                      progressError: "",
                      queued: queueRef.current.length,
                    }
                  : old,
              );
            }
          } catch (error) {
            if (live) {
              const message = pluginError(error);
              setTask(old =>
                old?.stage === "running" && old.id === runId
                  ? { ...old, progressError: message }
                  : old,
              );
            }
          }
          if (live) timer = window.setTimeout(() => void poll(), 350);
        };
        void poll();

        let report: ImportReport;
        try {
          report = await request<ImportReport>("distribution.apply", { ...currentSelection, concurrency }, applyRequestId);
        } finally {
          live = false;
          window.clearTimeout(timer);
        }

        const updated = new Map(report.items.map(item => [item.key, item]));
        const items = previous
          ? [
              ...previous.items.map(item => {
                const next = updated.get(item.key);
                if (next) updated.delete(item.key);
                return next ?? item;
              }),
              ...updated.values(),
            ]
          : report.items;
        const dismissedList = mode === "start" ? [] : (previous?.dismissedDowngrades ?? []);
        const dismissed = new Set(dismissedList);

        const retry =
          mode === "downgrade" || mode === "append"
            ? report.retry ?? previous?.retry
            : report.retry;
        if (mode === "append" && report.retry && previous?.retry && report.retry.token !== previous.retry.token) {
          void pluginCommand("distribution.discard", { token: previous.retry.token }).catch(() => {});
        }
        const rawDowngrade =
          mode === "retry" || mode === "append"
            ? report.downgrade ?? previous?.downgrade
            : report.downgrade;
        if (mode === "append" && report.downgrade && previous?.downgrade && report.downgrade.token !== previous.downgrade.token) {
          void pluginCommand("distribution.discard", { token: previous.downgrade.token }).catch(() => {});
        }
        const downgrade = normalizeDowngrade(rawDowngrade, dismissed);

        const cancelled = items.filter(item => item.error?.code === "CANCELLED").length;
        const downgradePending = downgrade?.keys.length ?? 0;
        const failed = items.filter(
          item => item.plugin?.error || (item.error && item.error.code !== "CANCELLED" && !item.downgradeBlocked),
        ).length;
        const succeeded = items.filter(item => item.plugin && !item.plugin.error).length;
        publishInstalled(
          report.items.flatMap(item => item.plugin ? [item.plugin] : []),
          report.items.flatMap(item => item.replacedId ? [item.replacedId] : []),
        );
        recordTokenOutcomes(mode === "retry" || mode === "downgrade" ? lastSourceTokenRef.current : currentSelection.token, report.items);

        for (const key of currentSelection.selected) activeKeysRef.current.delete(key);
        syncActiveKeys();

        const installed = items.flatMap(item => item.plugin ? [item.plugin] : []);
        const completedState: CompletedImport = {
          stage: "complete",
          id: runId,
          items,
          installed,
          succeeded,
          failed,
          cancelled,
          downgradePending,
          dismissedDowngrades: dismissedList,
          retry,
          downgrade,
        };

        offsetCompleted += report.items.filter(item => item.error?.code !== "CANCELLED").length;
        offsetFailed += report.items.filter(item => item.plugin?.error || (item.error && item.error.code !== "CANCELLED")).length;
        previous = completedState;
        runningTokenRef.current = null;
        flushDeferredDiscards();

        if (!stoppingRef.current && queueRef.current.length > 0) {
          selection = queueRef.current.shift()!;
          mode = "append";
          setTask(old =>
            old?.stage === "running" && old.id === runId
              ? {
                  ...old,
                  total: totalRef.current,
                  completed: offsetCompleted,
                  failed: offsetFailed,
                  queued: queueRef.current.length,
                }
              : old,
          );
        } else {
          selection = undefined;
          setTask(completedState);
        }
      }
    } catch (error) {
      const message = pluginError(error);
      setTask(
        previous
          ? {
              ...previous,
              id: runId,
              ...(mode === "retry" ? { retry: undefined } : {}),
              ...(mode === "downgrade" ? { downgrade: undefined, downgradePending: 0 } : {}),
              retryError: message,
            }
          : { stage: "failed", id: runId, message },
      );
    } finally {
      active.current = false;
      stoppingRef.current = false;
      runningTokenRef.current = null;
      runIdRef.current = null;
      queueRef.current = [];
      activeKeysRef.current.clear();
      syncActiveKeys();
      flushDeferredDiscards();
    }
  };

  const launch = (
    selection: ImportSelection,
    previous?: CompletedImport,
    mode: ImportMode = "start",
  ) => {
    if (active.current) return false;
    active.current = true;
    stoppingRef.current = false;
    queueRef.current = [];
    const id = crypto.randomUUID();
    runIdRef.current = id;
    totalRef.current = selection.selected.length;
    runningTokenRef.current = selection.token;
    if (mode === "start" || mode === "append") lastSourceTokenRef.current = selection.token;
    activeKeysRef.current = new Set(selection.selected);
    syncActiveKeys();
    setTask({
      stage: "running",
      id,
      total: selection.selected.length,
      completed: 0,
      failed: 0,
      currentName: "",
      progressReady: false,
      progressError: "",
      stopping: false,
      queued: 0,
    });
    void runBatch(selection, id, previous, mode);
    return true;
  };
  const discardOldCompletedTokens = (current: ActiveImport | ImportResult | null) => {
    if (current?.stage === "complete") {
      if (current.retry) {
        void pluginCommand("distribution.discard", { token: current.retry.token }).catch(() => {});
      }
      if (current.downgrade) {
        void pluginCommand("distribution.discard", { token: current.downgrade.token }).catch(() => {});
      }
    }
  };
  const start = (selection: ImportSelection) => {
    if (!launch(selection, undefined, "start")) return false;
    discardOldCompletedTokens(task);
    return true;
  };
  const enqueue = (selection: ImportSelection) => {
    const filtered = selection.selected.filter(key => !activeKeysRef.current.has(key));
    if (!filtered.length) return false;
    const nextSelection: ImportSelection = { ...selection, selected: filtered };
    if (active.current) {
      if (stoppingRef.current) return false;
      queueRef.current.push(nextSelection);
      for (const key of filtered) activeKeysRef.current.add(key);
      syncActiveKeys();
      totalRef.current += filtered.length;
      const runId = runIdRef.current;
      setTask(old =>
        old?.stage === "running" && old.id === runId
          ? { ...old, total: totalRef.current, queued: queueRef.current.length }
          : old,
      );
      return true;
    }
    const sameToken = task?.stage === "complete" && lastSourceTokenRef.current === selection.token;
    if (sameToken && task?.stage === "complete") {
      return launch(nextSelection, task, "append");
    }
    if (!launch(nextSelection, undefined, "start")) return false;
    discardOldCompletedTokens(task);
    return true;
  };
  const retryFailed = () => {
    if (task?.stage === "complete" && task.retry) launch(task.retry, task, "retry");
  };
  const confirmDowngrade = (keys: string[]) => {
    if (task?.stage !== "complete" || !task.downgrade) return false;
    const pendingSet = new Set(task.downgrade.keys);
    const chosen = keys.filter(key => pendingSet.has(key));
    if (!chosen.length) return false;
    return launch(
      {
        token: task.downgrade.token,
        selected: chosen,
        allowDowngrade: false,
        allowDowngradeKeys: chosen,
        installOnly: task.downgrade.installOnly,
        preserveUnselected: true,
      },
      task,
      "downgrade",
    );
  };
  const dismissDowngrade = (keys: string[]) => {
    if (task?.stage !== "complete" || !task.downgrade || !keys.length) return;
    const nextDismissed = [...new Set([...task.dismissedDowngrades, ...keys])];
    const nextDowngrade = normalizeDowngrade(task.downgrade, new Set(nextDismissed));
    setTask({
      ...task,
      dismissedDowngrades: nextDismissed,
      downgrade: nextDowngrade,
      downgradePending: nextDowngrade?.keys.length ?? 0,
    });
  };
  const markRestored = (key: string, restored: InstalledPlugin) => {
    publishInstalled([restored]);
    setTask(previous => {
      if (previous?.stage !== "complete") return previous;
      const items = previous.items.map(item =>
        item.key === key
          ? { ...item, plugin: restored, error: null, downgradeBlocked: false, restoredToVersion: restored.meta.version }
          : item,
      );
      const installed = items.flatMap(item => item.plugin ? [item.plugin] : []);
      return { ...previous, items, installed };
    });
  };
  const cancel = () => {
    if (task?.stage !== "running" || task.stopping) return;
    stoppingRef.current = true;
    for (const queued of queueRef.current) {
      for (const key of queued.selected) activeKeysRef.current.delete(key);
    }
    queueRef.current = [];
    syncActiveKeys();
    setTask({ ...task, stopping: true, queued: 0 });
    request.cancelAll();
  };
  const outcomesForToken = useCallback(
    (tok: string | null | undefined): Record<string, ImportOutcome> => (tok ? tokenOutcomes[tok] ?? {} : {}),
    [tokenOutcomes],
  );
  return {
    start,
    enqueue,
    cancel,
    retryFailed,
    confirmDowngrade,
    dismissDowngrade,
    markRestored,
    discardTokenWhenIdle,
    activeKeys,
    outcomesForToken,
    running: task?.stage === "running" ? task : null,
    result: task?.stage === "running" ? null : task,
  };
}
