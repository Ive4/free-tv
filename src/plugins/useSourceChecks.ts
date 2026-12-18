import { useCallback, useRef, useState, type Dispatch, type SetStateAction } from "react";
import { pluginCommand, pluginError, type InstalledPlugin, type SourceCheck } from "./client";
import { usePluginRequests } from "./usePluginRequests";

export const DEFAULT_SOURCE_CHECK_CONCURRENCY = 8;
export const MAX_SOURCE_CHECK_CONCURRENCY = 32;
export const DEFAULT_SOURCE_CHECK_TIMEOUT = 12;
export const MAX_SOURCE_CHECK_TIMEOUT = 60;
export const DEFAULT_SOURCE_CHECK_AUTO_DAYS = 3;
export const SOURCE_CHECK_AUTO_DAYS_OPTIONS = [0, 1, 3, 7, 14, 30] as const;
export const DEFAULT_SOURCE_CHECK_QUERY = "的,a";

const LAST_AUTO_CHECK_KEY = "hpp.sourceCheck.lastAutoAt";

export function readLastAutoSourceCheckAt(): number {
  try {
    const value = Number(localStorage.getItem(LAST_AUTO_CHECK_KEY));
    return Number.isFinite(value) && value > 0 ? value : 0;
  } catch {
    return 0;
  }
}

export function writeLastAutoSourceCheckAt(at: number) {
  try {
    localStorage.setItem(LAST_AUTO_CHECK_KEY, String(at));
  } catch {
    // ignore storage quota errors
  }
}

export type SourceCheckScope = { kind: "all" } | { kind: "group"; key: string } | { kind: "plugin"; id: string };

export interface SourceCheckProgress {
  scope: SourceCheckScope;
  activeIds: ReadonlySet<string>;
  total: number;
  completed: number;
  running: boolean;
  stopped: boolean;
  auto: boolean;
  error: string;
}

export interface SourceCheckRunOptions {
  auto?: boolean;
  includeInvalid?: boolean;
}

export const canCheckSource = (plugin: InstalledPlugin) => plugin.enabled && plugin.meta.kind !== "resolver";
export const canScanSource = (plugin: InstalledPlugin) => canCheckSource(plugin) && !plugin.sourceInvalid;

export function useSourceChecks(
  setPlugins: Dispatch<SetStateAction<InstalledPlugin[]>>,
  concurrency: number,
  timeoutSec: number,
  defaultQuery: string,
  reload: () => Promise<void>,
) {
  const request = usePluginRequests();
  const active = useRef<{ stopped: boolean } | null>(null);
  const [progress, setProgress] = useState<SourceCheckProgress | null>(null);

  const run = useCallback(async (
    plugins: InstalledPlugin[],
    scope: SourceCheckScope,
    query?: string,
    options?: SourceCheckRunOptions,
  ) => {
    const auto = options?.auto === true;
    const filterFn = scope.kind === "plugin" || auto || options?.includeInvalid ? canCheckSource : canScanSource;
    const targets = plugins.filter(filterFn);
    if (active.current || !targets.length) return;

    const operation = { stopped: false };
    active.current = operation;
    const queue = targets.values();
    const inFlight = new Set<string>();
    const results: { plugin: InstalledPlugin; revision: string; check: SourceCheck }[] = [];
    let completed = 0;
    let error = "";
    const report = (running: boolean) => setProgress({
      scope, activeIds: new Set(inFlight), total: targets.length, completed, running, stopped: operation.stopped, auto, error,
    });
    const effectiveConcurrency = auto ? Math.min(concurrency, 3) : concurrency;
    const worker = async () => {
      for (const plugin of queue) {
        if (operation.stopped) break;
        const id = plugin.meta.id;
        inFlight.add(id);
        report(true);
        const effectiveQuery = query?.trim()
          || plugin.sourceCheckQuery?.trim()
          || defaultQuery.trim()
          || undefined;
        try {
          const result = await request<{ revision: string; check: SourceCheck }>("source.check", {
            id,
            query: effectiveQuery,
            timeoutSec,
          });
          if (!operation.stopped) {
            results.push({ plugin, revision: result.revision, check: result.check });
            if (!auto) {
              setPlugins(old => old.map(p => p.meta.id === id && p.revision === result.revision
                ? { ...p, sourceCheck: result.check } : p));
            }
          }
        } catch (failure) {
          if (!operation.stopped && !(failure && typeof failure === "object" && "code" in failure && failure.code === "CANCELLED")) {
            error ||= plugin.meta.name + " · " + pluginError(failure);
          }
        }
        inFlight.delete(id);
        if (!operation.stopped) completed++;
        report(true);
      }
    };
    await Promise.all(Array.from({ length: Math.min(effectiveConcurrency, targets.length) }, worker));

    if (!auto && scope.kind === "all" && !operation.stopped && results.length > 0) {
      writeLastAutoSourceCheckAt(Date.now());
    }
    if (auto && !operation.stopped && results.length > 0) {
      const failed = results.filter(item => item.check.state === "unavailable");
      const networkFailed = failed.filter(item => item.check.networkError);
      const suspectedOutage = results.length >= 5
        && failed.length / results.length >= 0.9
        && networkFailed.length / failed.length >= 0.8;
      if (suspectedOutage) {
        error = "检测到网络或代理异常，本次自动检测已跳过自动标记无效";
      } else {
        const toInvalidate = failed
          .filter(item => !item.plugin.sourceInvalid)
          .map(item => ({ id: item.plugin.meta.id, revision: item.revision }));
        const toRestore = results
          .filter(item => item.check.state === "available" && item.plugin.sourceInvalid)
          .map(item => ({ id: item.plugin.meta.id, revision: item.revision }));
        try {
          if (toInvalidate.length) {
            await pluginCommand("source.setAvailability", { mode: "invalid", targets: toInvalidate });
          }
          if (toRestore.length) {
            await pluginCommand("source.setAvailability", { mode: "restore", targets: toRestore });
          }
          writeLastAutoSourceCheckAt(Date.now());
        } catch (failure) {
          error ||= pluginError(failure);
        }
      }
    }

    await reload();
    active.current = null;
    report(false);
  }, [concurrency, timeoutSec, defaultQuery, reload, request, setPlugins]);

  const stop = useCallback(() => {
    if (!active.current || active.current.stopped) return;
    active.current.stopped = true;
    setProgress(old => old && { ...old, stopped: true });
    request.cancelAll();
  }, [request]);

  return { progress, run, stop };
}
