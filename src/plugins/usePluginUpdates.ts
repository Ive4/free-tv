import { useCallback, useEffect, useRef, useState } from "react";
import { pluginCommand, pluginError } from "./client";
import type { UpdateProgress, UpdateState, UpdateStatus } from "./updateClient";

export type UpdateTaskKind = "check" | "install";

export interface ActiveUpdateTask {
  id: string;
  requestId: string;
  kind: UpdateTaskKind;
  scope: string;
  actionKey: string;
  total: number;
  completed: number;
  available: number;
  installed: number;
  deferred: number;
  failed: number;
  currentName: string;
  stopping: boolean;
}

export interface UpdateFeedback {
  scope: string;
  message: string;
  isError?: boolean;
}

export interface CompletedUpdateTask {
  id: string;
  kind: UpdateTaskKind;
  scope: string;
  message: string;
  isError?: boolean;
  cancelled?: boolean;
  availableIds?: string[];
  deferredCount?: number;
}

export interface CheckUpdateOptions<TPreview extends { token: string; items: unknown[] }> {
  keepPreview?: boolean;
  onPreview?: (preview: TPreview, statuses: UpdateStatus[]) => boolean;
}

export interface InstallUpdateOptions {
  deferPlaying?: boolean;
  silent?: boolean;
}

function isCancelled(error: unknown): boolean {
  return !!error && typeof error === "object" && (error as { code?: unknown }).code === "CANCELLED";
}

function formatCheckMessage(ids: string[], statuses: UpdateStatus[]): { message: string; isError: boolean; availableIds: string[] } {
  const availableIds = statuses.filter(item => item.status === "available").map(item => item.id);
  const failed = statuses.filter(item => item.status === "failed");
  const noSource = statuses.filter(item => item.status === "noSource").length;
  if (ids.length === 1) {
    const only = statuses[0];
    if (!only || only.status === "current") return { message: "已是最新版本", isError: false, availableIds };
    if (only.status === "available") return { message: "发现新版本，可直接后台更新", isError: false, availableIds };
    if (only.status === "noSource") return { message: "没有远程更新地址，可通过导入替换文件", isError: false, availableIds };
    return {
      message: only.error?.message || "检查更新失败",
      isError: only.status === "failed",
      availableIds,
    };
  }
  if (availableIds.length > 0) {
    const parts = [`发现 ${availableIds.length} 个插件有更新`];
    if (failed.length > 0) parts.push(`${failed.length} 个检查失败`);
    return { message: parts.join(" · "), isError: false, availableIds };
  }
  if (failed.length === ids.length) {
    return { message: failed[0]?.error?.message || "检查更新失败", isError: true, availableIds };
  }
  if (noSource === ids.length) {
    return { message: "所选插件均没有远程更新地址", isError: false, availableIds };
  }
  const parts = ["已是最新版本"];
  if (noSource > 0) parts.push(`${noSource} 个无更新地址`);
  if (failed.length > 0) parts.push(`${failed.length} 个检查失败`);
  return { message: parts.join(" · "), isError: false, availableIds };
}

function formatInstallMessage(
  ids: string[],
  installed: number,
  deferred: number,
  failed: { error?: { message: string } }[],
): { message: string; isError: boolean } {
  if (failed.length && installed === 0 && deferred === 0) {
    return { message: failed[0]?.error?.message || "安装更新失败", isError: true };
  }
  const parts: string[] = [];
  if (installed > 0) parts.push(ids.length === 1 ? "已更新到最新版本" : `已更新 ${installed} 个插件`);
  if (deferred > 0) parts.push(`${deferred} 个将在播放结束后安装`);
  if (failed.length > 0) parts.push(`${failed.length} 个失败`);
  return {
    message: parts.join(" · ") || "已是最新版本",
    isError: failed.length > 0,
  };
}

export function usePluginUpdates(
  refreshUpdates: () => Promise<void>,
  reload: () => Promise<void>,
) {
  const [running, setRunning] = useState<ActiveUpdateTask | null>(null);
  const [feedback, setFeedback] = useState<UpdateFeedback | null>(null);
  const [result, setResult] = useState<CompletedUpdateTask | null>(null);
  const runningRef = useRef<ActiveUpdateTask | null>(null);
  const deferredManualIdsRef = useRef<Set<string>>(new Set());

  const setActive = (next: ActiveUpdateTask | null) => {
    runningRef.current = next;
    setRunning(next);
  };

  const startPolling = (requestId: string, runId: string) => {
    let live = true;
    let timer = 0;
    const poll = async () => {
      try {
        const snapshot = await pluginCommand<UpdateProgress | null>("updates.progress", { requestId });
        if (live && snapshot && runningRef.current?.id === runId) {
          setActive({
            ...runningRef.current,
            total: snapshot.total,
            completed: snapshot.completed,
            available: snapshot.available,
            installed: snapshot.installed,
            deferred: snapshot.deferred,
            failed: snapshot.failed,
            currentName: snapshot.currentName || runningRef.current.currentName,
          });
        }
      } catch {
        // Progress polling is best-effort while the main command executes.
      }
      if (live) timer = window.setTimeout(() => void poll(), 350);
    };
    void poll();
    return () => {
      live = false;
      window.clearTimeout(timer);
    };
  };

  const check = useCallback(async <TPreview extends { token: string; items: unknown[] }>(
    ids: string[],
    scope: string,
    actionKey: string,
    options?: CheckUpdateOptions<TPreview>,
  ): Promise<boolean> => {
    if (!ids.length || runningRef.current) return false;
    const runId = crypto.randomUUID();
    const requestId = crypto.randomUUID();
    setFeedback(null);
    setActive({
      id: runId,
      requestId,
      kind: "check",
      scope,
      actionKey,
      total: ids.length,
      completed: 0,
      available: 0,
      installed: 0,
      deferred: 0,
      failed: 0,
      currentName: "",
      stopping: false,
    });
    const stopPolling = startPolling(requestId, runId);
    try {
      const res = await pluginCommand<{ preview: TPreview; statuses: UpdateStatus[] }>("updates.check", { ids, requestId });
      let claimed = false;
      if (options?.keepPreview && options.onPreview) {
        claimed = options.onPreview(res.preview, res.statuses);
      }
      if (!claimed && res.preview?.token) {
        void pluginCommand("distribution.discard", { token: res.preview.token }).catch(() => {});
      }
      await refreshUpdates();
      const summary = formatCheckMessage(ids, res.statuses);
      setFeedback({ scope, message: summary.message, isError: summary.isError });
      setResult({
        id: runId,
        kind: "check",
        scope,
        message: summary.message,
        isError: summary.isError,
        availableIds: summary.availableIds,
      });
      return true;
    } catch (error) {
      if (isCancelled(error)) {
        const message = "已取消检查更新";
        setFeedback({ scope, message });
        setResult({ id: runId, kind: "check", scope, message, cancelled: true });
      } else {
        const message = pluginError(error);
        setFeedback({ scope, message, isError: true });
        setResult({ id: runId, kind: "check", scope, message, isError: true });
      }
      return false;
    } finally {
      stopPolling();
      setActive(null);
    }
  }, [refreshUpdates]);

  const install = useCallback(async (
    ids: string[],
    scope: string,
    actionKey: string,
    options?: InstallUpdateOptions,
  ): Promise<boolean> => {
    if (!ids.length || runningRef.current) return false;
    const deferPlaying = options?.deferPlaying ?? true;
    const silent = options?.silent ?? false;
    const runId = crypto.randomUUID();
    const requestId = crypto.randomUUID();
    if (!silent) setFeedback(null);
    setActive({
      id: runId,
      requestId,
      kind: "install",
      scope,
      actionKey,
      total: ids.length,
      completed: 0,
      available: 0,
      installed: 0,
      deferred: 0,
      failed: 0,
      currentName: "",
      stopping: false,
    });
    const stopPolling = startPolling(requestId, runId);
    try {
      const state = await pluginCommand<UpdateState>("updates.install", { ids, requestId, deferPlaying });
      const itemsById = new Map(state.items.map(item => [item.id, item]));
      let installed = 0;
      let deferred = 0;
      const failed: { error?: { message: string } }[] = [];
      for (const id of ids) {
        const notice = itemsById.get(id);
        if (notice?.status === "deferred") {
          deferred++;
          deferredManualIdsRef.current.add(id);
        } else {
          deferredManualIdsRef.current.delete(id);
          if (notice?.status === "installed") installed++;
          else if (notice?.status === "failed") failed.push(notice);
        }
      }
      await refreshUpdates();
      if (state.changed) await reload();
      const summary = formatInstallMessage(ids, installed, deferred, failed);
      if (!silent || installed > 0 || failed.length > 0) {
        setFeedback({ scope, message: summary.message, isError: summary.isError });
        setResult({
          id: runId,
          kind: "install",
          scope,
          message: summary.message,
          isError: summary.isError,
          deferredCount: deferred,
        });
      }
      return true;
    } catch (error) {
      await refreshUpdates().catch(() => {});
      await reload().catch(() => {});
      if (isCancelled(error)) {
        const message = "已取消安装更新";
        setFeedback({ scope, message });
        setResult({ id: runId, kind: "install", scope, message, cancelled: true });
      } else {
        const message = pluginError(error);
        setFeedback({ scope, message, isError: true });
        setResult({ id: runId, kind: "install", scope, message, isError: true });
      }
      return false;
    } finally {
      stopPolling();
      setActive(null);
    }
  }, [refreshUpdates, reload]);

  const cancel = useCallback(() => {
    const current = runningRef.current;
    if (!current || current.stopping) return;
    setActive({ ...current, stopping: true });
    void pluginCommand("cancel", { requestId: current.requestId }).catch(() => {});
  }, []);

  const forgetDeferred = useCallback((id: string) => {
    deferredManualIdsRef.current.delete(id);
  }, []);

  useEffect(() => {
    const onIdle = () => {
      if (runningRef.current || !deferredManualIdsRef.current.size) return;
      const pending = [...deferredManualIdsRef.current];
      void install(pending, "all", "updates:install-deferred", { deferPlaying: true, silent: true });
    };
    window.addEventListener("hpp.playback.idle", onIdle);
    return () => window.removeEventListener("hpp.playback.idle", onIdle);
  }, [install]);

  return { running, feedback, result, check, install, cancel, forgetDeferred };
}
