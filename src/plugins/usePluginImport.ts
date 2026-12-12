import { useRef, useState } from "react";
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
export type ActiveImport = { stage: "running"; id: string; total: number; stopping: boolean };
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

export function usePluginImport(publishInstalled: (plugins: InstalledPlugin[], removedIds?: string[]) => void, concurrency = 8) {
  const request = usePluginRequests();
  const active = useRef(false);
  const [task, setTask] = useState<ActiveImport | ImportResult | null>(null);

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

  const apply = async (
    selection: ImportSelection,
    id: string,
    previous?: CompletedImport,
    mode: "start" | "retry" | "downgrade" = "start",
  ) => {
    try {
      const report = await request<ImportReport>("distribution.apply", { ...selection, concurrency }, id);
      const updated = new Map(report.items.map(item => [item.key, item]));
      const items = previous ? previous.items.map(item => updated.get(item.key) ?? item) : report.items;
      const dismissedList = mode === "start" ? [] : (previous?.dismissedDowngrades ?? []);
      const dismissed = new Set(dismissedList);

      const retry =
        mode === "downgrade"
          ? report.retry ?? previous?.retry
          : report.retry;
      const rawDowngrade =
        mode === "retry"
          ? report.downgrade ?? previous?.downgrade
          : report.downgrade;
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
      const installed = items.flatMap(item => item.plugin ? [item.plugin] : []);
      setTask({
        stage: "complete",
        id,
        items,
        installed,
        succeeded,
        failed,
        cancelled,
        downgradePending,
        dismissedDowngrades: dismissedList,
        retry,
        downgrade,
      });
    } catch (error) {
      const message = pluginError(error);
      setTask(
        previous
          ? {
              ...previous,
              id,
              ...(mode === "retry" ? { retry: undefined } : {}),
              ...(mode === "downgrade" ? { downgrade: undefined, downgradePending: 0 } : {}),
              retryError: message,
            }
          : { stage: "failed", id, message },
      );
    } finally {
      active.current = false;
    }
  };

  const launch = (
    selection: ImportSelection,
    previous?: CompletedImport,
    mode: "start" | "retry" | "downgrade" = "start",
  ) => {
    if (active.current) return false;
    active.current = true;
    const id = crypto.randomUUID();
    setTask({ stage: "running", id, total: selection.selected.length, stopping: false });
    void apply(selection, id, previous, mode);
    return true;
  };
  const start = (selection: ImportSelection) => {
    if (!launch(selection, undefined, "start")) return false;
    if (task?.stage === "complete") {
      if (task.retry) {
        void pluginCommand("distribution.discard", { token: task.retry.token }).catch(() => {});
      }
      if (task.downgrade) {
        void pluginCommand("distribution.discard", { token: task.downgrade.token }).catch(() => {});
      }
    }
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
    setTask({ ...task, stopping: true });
    request.cancelAll();
  };
  return {
    start,
    cancel,
    retryFailed,
    confirmDowngrade,
    dismissDowngrade,
    markRestored,
    running: task?.stage === "running" ? task : null,
    result: task?.stage === "running" ? null : task,
  };
}
