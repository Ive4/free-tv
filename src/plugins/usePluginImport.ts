import { useRef, useState } from "react";
import { pluginCommand, pluginError, type InstalledPlugin } from "./client";
import type { PluginFailure } from "./protocol";
import { usePluginRequests } from "./usePluginRequests";

type ImportSelection = { token: string; selected: string[]; allowDowngrade: boolean; installOnly: boolean };
type ImportOutcome = { key: string; id: string; name: string; plugin: InstalledPlugin | null; error: PluginFailure | null };
type ImportReport = { items: ImportOutcome[]; retry?: ImportSelection };
export type ActiveImport = { stage: "running"; id: string; total: number; stopping: boolean };
type CompletedImport = {
  stage: "complete"; id: string; items: ImportOutcome[]; installed: InstalledPlugin[];
  succeeded: number; failed: number; cancelled: number; retry?: ImportSelection; retryError?: string;
};
export type ImportResult = CompletedImport | { stage: "failed"; id: string; message: string };

export function usePluginImport(publishInstalled: (plugins: InstalledPlugin[]) => void) {
  const request = usePluginRequests();
  const active = useRef(false);
  const [task, setTask] = useState<ActiveImport | ImportResult | null>(null);

  const apply = async (selection: ImportSelection, id: string, previous?: CompletedImport) => {
    try {
      const report = await request<ImportReport>("distribution.apply", selection, id);
      const retried = new Map(report.items.map(item => [item.key, item]));
      const items = previous ? previous.items.map(item => retried.get(item.key) ?? item) : report.items;
      const cancelled = items.filter(item => item.error?.code === "CANCELLED").length;
      const failed = items.filter(item => item.plugin?.error || (item.error && item.error.code !== "CANCELLED")).length;
      publishInstalled(report.items.flatMap(item => item.plugin ? [item.plugin] : []));
      const installed = items.flatMap(item => item.plugin ? [item.plugin] : []);
      setTask({ stage: "complete", id, items, installed, succeeded: items.length - failed - cancelled, failed, cancelled, retry: report.retry });
    } catch (error) {
      const message = pluginError(error);
      setTask(previous ? { ...previous, id, retry: undefined, retryError: message } : { stage: "failed", id, message });
    } finally {
      active.current = false;
    }
  };

  const launch = (selection: ImportSelection, previous?: CompletedImport) => {
    if (active.current) return false;
    active.current = true;
    const id = crypto.randomUUID();
    setTask({ stage: "running", id, total: selection.selected.length, stopping: false });
    void apply(selection, id, previous);
    return true;
  };
  const start = (selection: ImportSelection) => {
    if (!launch(selection)) return false;
    if (task?.stage === "complete" && task.retry) {
      void pluginCommand("distribution.discard", { token: task.retry.token }).catch(() => {});
    }
    return true;
  };
  const retryFailed = () => {
    if (task?.stage === "complete" && task.retry) launch(task.retry, task);
  };
  const cancel = () => {
    if (task?.stage !== "running" || task.stopping) return;
    setTask({ ...task, stopping: true });
    request.cancelAll();
  };
  return {
    start, cancel, retryFailed,
    running: task?.stage === "running" ? task : null,
    result: task?.stage === "running" ? null : task,
  };
}
