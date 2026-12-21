import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Button, GlassNativeSelect } from "../components/ui";
import { LoadingSpinner } from "../components/LoadingStatus";
import { IActivity, ICheck, IChevronDown, ISquare } from "../icons";
import {
  pluginCommand,
  pluginError,
  type ProxyNodeTestReport,
  type ProxyNodeTestResult,
  type ProxyProfile,
} from "./client";

const MAX_CACHED_PROFILES = 6;
const POLL_INTERVAL_MS = 350;
const nodeTestCache = new Map<string, Record<string, ProxyNodeTestResult>>();

export function proxyProfileKey(profile: ProxyProfile | null): string {
  if (!profile) return "";
  const groups = profile.groups
    .map(group => `${group.name}:${group.nodes.join("\0")}`)
    .join("\n");
  return `${profile.id}\n${profile.name}\n${profile.updatedAt ?? ""}\n${groups}`;
}

function readCache(key: string): Record<string, ProxyNodeTestResult> {
  if (!key) return {};
  return nodeTestCache.get(key) ?? {};
}

function writeCache(key: string, value: Record<string, ProxyNodeTestResult>) {
  if (!key) return;
  if (nodeTestCache.has(key)) nodeTestCache.delete(key);
  nodeTestCache.set(key, value);
  while (nodeTestCache.size > MAX_CACHED_PROFILES) {
    const oldest = nodeTestCache.keys().next().value;
    if (oldest === undefined) break;
    nodeTestCache.delete(oldest);
  }
}

function mergeResults(
  current: Record<string, ProxyNodeTestResult>,
  incoming: ProxyNodeTestResult[],
): Record<string, ProxyNodeTestResult> {
  if (incoming.length === 0) return current;
  const next = { ...current };
  for (const item of incoming) next[item.name] = item;
  return next;
}

function formatNodeOption(node: string, result?: ProxyNodeTestResult): string {
  if (!result) return node;
  if (result.ok && result.ms !== undefined) return `${node} (${result.ms} ms)`;
  return `${node} (${result.error || "不可用"})`;
}

function latencyTier(result?: ProxyNodeTestResult): "fast" | "medium" | "slow" | "fail" | "idle" {
  if (!result) return "idle";
  if (!result.ok) return "fail";
  const ms = result.ms ?? 0;
  if (ms <= 300) return "fast";
  if (ms <= 800) return "medium";
  return "slow";
}

function createRequestId(): string {
  return `proxy-nodes-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

export function useProxyNodeTest({
  profile,
  draftId,
  profileId,
}: {
  profile: ProxyProfile | null;
  draftId?: string;
  profileId?: string;
}) {
  const profileKey = useMemo(() => proxyProfileKey(profile), [profile]);
  const [testing, setTesting] = useState(false);
  const [testingNodes, setTestingNodes] = useState<ReadonlySet<string>>(() => new Set());
  const [progress, setProgress] = useState<{ tested: number; total: number; available: number } | null>(null);
  const [results, setResults] = useState<Record<string, ProxyNodeTestResult>>(() => readCache(profileKey));
  const [error, setError] = useState("");
  const mountedRef = useRef(true);
  const runIdRef = useRef(0);
  const activeRequestRef = useRef<string | null>(null);
  const timerRef = useRef<number | null>(null);
  const resultsRef = useRef(results);
  resultsRef.current = results;

  const stopTimer = useCallback(() => {
    if (timerRef.current !== null) {
      window.clearInterval(timerRef.current);
      timerRef.current = null;
    }
  }, []);

  const stopTest = useCallback(() => {
    runIdRef.current += 1;
    stopTimer();
    const requestId = activeRequestRef.current;
    activeRequestRef.current = null;
    if (requestId) {
      void pluginCommand("cancel", { requestId }).catch(() => {});
    }
    if (mountedRef.current) {
      setTesting(false);
      setTestingNodes(new Set());
      setProgress(null);
    }
  }, [stopTimer]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      runIdRef.current += 1;
      stopTimer();
      const requestId = activeRequestRef.current;
      activeRequestRef.current = null;
      if (requestId) {
        void pluginCommand("cancel", { requestId }).catch(() => {});
      }
    };
  }, [stopTimer]);

  useEffect(() => {
    const cached = readCache(profileKey);
    resultsRef.current = cached;
    setResults(cached);
    setProgress(null);
    setError("");
  }, [profileKey]);

  useEffect(() => {
    return () => {
      runIdRef.current += 1;
      stopTimer();
      const requestId = activeRequestRef.current;
      activeRequestRef.current = null;
      if (requestId) {
        void pluginCommand("cancel", { requestId }).catch(() => {});
      }
      if (mountedRef.current) {
        setTesting(false);
        setTestingNodes(new Set());
        setProgress(null);
      }
    };
  }, [profileKey, draftId, profileId, stopTimer]);

  const testNodes = useCallback(async (options?: { group?: string; nodes?: string[] }) => {
    if (!profile) return;
    const targetNames = (() => {
      if (options?.nodes?.length) return Array.from(new Set(options.nodes));
      if (options?.group) {
        return Array.from(new Set(profile.groups.find(group => group.name === options.group)?.nodes ?? []));
      }
      return Array.from(new Set(profile.groups.flatMap(group => group.nodes)));
    })();
    if (targetNames.length === 0) return;

    stopTest();
    const runId = ++runIdRef.current;
    const requestId = createRequestId();
    activeRequestRef.current = requestId;

    const cleared = { ...resultsRef.current };
    for (const name of targetNames) delete cleared[name];
    resultsRef.current = cleared;
    writeCache(profileKey, cleared);
    setResults(cleared);
    setTesting(true);
    setTestingNodes(new Set(targetNames));
    setProgress({ tested: 0, total: targetNames.length, available: 0 });
    setError("");

    let polling = false;
    const applyReport = (report: ProxyNodeTestReport) => {
      const merged = mergeResults(resultsRef.current, report.results);
      resultsRef.current = merged;
      writeCache(profileKey, merged);
      setResults(merged);
      setProgress({ tested: report.tested, total: report.total, available: report.available });
      setTestingNodes(current => {
        if (current.size === 0) return current;
        const next = new Set(current);
        for (const item of report.results) next.delete(item.name);
        return next;
      });
    };

    timerRef.current = window.setInterval(() => {
      if (polling || runIdRef.current !== runId || !mountedRef.current) return;
      polling = true;
      void pluginCommand<ProxyNodeTestReport | null>("proxy.nodes.progress", { requestId })
        .then(snapshot => {
          if (snapshot && runIdRef.current === runId && mountedRef.current) {
            applyReport(snapshot);
          }
        })
        .catch(() => {})
        .finally(() => { polling = false; });
    }, POLL_INTERVAL_MS);

    try {
      const report = await pluginCommand<ProxyNodeTestReport>("proxy.nodes.test", {
        draftId,
        profileId: draftId ? undefined : profileId,
        group: options?.group,
        nodes: options?.nodes,
        requestId,
      });
      if (runIdRef.current === runId && mountedRef.current) {
        applyReport(report);
        setTestingNodes(new Set());
      }
    } catch (failure) {
      if (runIdRef.current === runId && mountedRef.current) {
        setError(pluginError(failure));
      }
    } finally {
      if (runIdRef.current === runId) {
        stopTimer();
        activeRequestRef.current = null;
        if (mountedRef.current) {
          setTesting(false);
          setTestingNodes(new Set());
        }
      }
    }
  }, [profile, profileKey, draftId, profileId, stopTest, stopTimer]);

  return { testing, testingNodes, progress, results, error, testNodes, stopTest };
}

export function ProxyNodeGroups({
  profile,
  disabled = false,
  compact = false,
  forcedTheme,
  results,
  testing,
  testingNodes,
  progress,
  error,
  onSelectNode,
  onTestAll,
  onTestGroup,
  onStopTest,
}: {
  profile: ProxyProfile;
  disabled?: boolean;
  compact?: boolean;
  forcedTheme?: "dark" | "light";
  results: Record<string, ProxyNodeTestResult>;
  testing: boolean;
  testingNodes: ReadonlySet<string>;
  progress: { tested: number; total: number; available: number } | null;
  error: string;
  onSelectNode: (groupName: string, nodeName: string) => void;
  onTestAll: () => void;
  onTestGroup: (groupName: string) => void;
  onStopTest: () => void;
}) {
  const profileKey = useMemo(() => proxyProfileKey(profile), [profile]);
  const [expandedGroups, setExpandedGroups] = useState<Record<string, boolean>>({});
  const [onlyAvailableByGroup, setOnlyAvailableByGroup] = useState<Record<string, boolean>>({});

  useEffect(() => {
    setExpandedGroups({});
    setOnlyAvailableByGroup({});
  }, [profileKey]);

  const summary = useMemo(() => {
    const uniqueNodes = Array.from(new Set(profile.groups.flatMap(group => group.nodes)));
    let tested = 0;
    let available = 0;
    for (const node of uniqueNodes) {
      const result = results[node];
      if (!result) continue;
      tested += 1;
      if (result.ok) available += 1;
    }
    return { total: uniqueNodes.length, tested, available };
  }, [profile.groups, results]);

  const handleTestAll = () => {
    if (profile.groups.length > 0 && !profile.groups.some(group => expandedGroups[group.name])) {
      setExpandedGroups(current => ({ ...current, [profile.groups[0].name]: true }));
    }
    onTestAll();
  };

  const handleTestGroup = (groupName: string) => {
    setExpandedGroups(current => ({ ...current, [groupName]: true }));
    onTestGroup(groupName);
  };

  if (profile.groups.length === 0) return null;

  const statusText = testing
    ? `已测 ${progress?.tested ?? summary.tested}/${progress?.total ?? summary.total} · 可用 ${progress?.available ?? summary.available}`
    : summary.tested > 0
      ? summary.tested === summary.total
        ? `可用 ${summary.available}/${summary.total}`
        : `已测 ${summary.tested}/${summary.total} · 可用 ${summary.available}`
      : "";

  return (
    <section
      className={`hg-proxy-groups${compact ? " is-compact" : ""}`}
      aria-labelledby={compact ? undefined : "proxy-groups-title"}
      aria-label={compact ? "代理组与节点测速" : undefined}
    >
      <div className="hg-proxy-groups-head">
        <div className="hg-proxy-groups-title-row">
          {!compact && <h3 id="proxy-groups-title">代理组</h3>}
          {statusText && (
            <span className="hg-proxy-test-summary" role="status">
              {testing && <LoadingSpinner size={12}/>}
              <span>{statusText}</span>
            </span>
          )}
        </div>
        {testing ? (
          <Button size="sm" onClick={onStopTest}>
            <ISquare size={13}/>停止测试
          </Button>
        ) : (
          <Button size="sm" disabled={disabled || summary.total === 0} onClick={handleTestAll}>
            <IActivity size={14}/>测试节点
          </Button>
        )}
      </div>

      {error && <p className="hg-proxy-node-error" role="alert">{error}</p>}

      {profile.groups.map(group => {
        const selected = profile.nodes[group.name] ?? "";
        const expanded = !!expandedGroups[group.name];
        const onlyAvailable = !!onlyAvailableByGroup[group.name];
        let groupTested = 0;
        let groupAvailable = 0;
        for (const node of group.nodes) {
          const item = results[node];
          if (!item) continue;
          groupTested += 1;
          if (item.ok) groupAvailable += 1;
        }
        const orderedNodes = groupTested > 0
          ? group.nodes
            .map((node, index) => ({ node, index, result: results[node] }))
            .sort((a, b) => {
              const rank = (item?: ProxyNodeTestResult) => (!item ? 1 : item.ok ? 0 : 2);
              const diff = rank(a.result) - rank(b.result);
              if (diff !== 0) return diff;
              if (a.result?.ok && b.result?.ok) {
                const msDiff = (a.result.ms ?? Number.MAX_SAFE_INTEGER) - (b.result.ms ?? Number.MAX_SAFE_INTEGER);
                if (msDiff !== 0) return msDiff;
              }
              return a.index - b.index;
            })
            .map(entry => entry.node)
          : group.nodes;
        const visibleNodes = onlyAvailable
          ? orderedNodes.filter(node => results[node]?.ok)
          : orderedNodes;

        return (
          <div className="hg-proxy-group-card" key={group.name}>
            <label className={compact ? "hg-player-proxy-field" : "hg-proxy-line"}>
              <span>{group.name}</span>
              <GlassNativeSelect
                forcedTheme={forcedTheme}
                aria-label={`${group.name} 节点`}
                value={selected}
                disabled={disabled}
                onChange={event => onSelectNode(group.name, event.target.value)}
              >
                <option value="">自动换节点</option>
                {group.nodes.map(node => (
                  <option key={node} value={node}>{formatNodeOption(node, results[node])}</option>
                ))}
              </GlassNativeSelect>
            </label>

            <button
              type="button"
              className="hg-proxy-group-toggle"
              aria-expanded={expanded}
              onClick={() => setExpandedGroups(current => ({ ...current, [group.name]: !expanded }))}
            >
              <span>{groupTested > 0 ? `可用 ${groupAvailable} / ${group.nodes.length}` : `${group.nodes.length} 个节点`}</span>
              <span className="hg-proxy-group-toggle-label">
                {expanded ? "收起" : "查看节点"}
                <IChevronDown size={14} className={expanded ? "is-open" : undefined}/>
              </span>
            </button>

            {expanded && (
              <div className="hg-proxy-node-panel">
                {(groupTested > 0 || profile.groups.length > 1) && (
                  <div className="hg-proxy-node-toolbar">
                    {groupTested > 0 && (
                      <button
                        type="button"
                        className="hg-proxy-filter-chip"
                        aria-pressed={onlyAvailable}
                        onClick={() => setOnlyAvailableByGroup(current => ({
                          ...current,
                          [group.name]: !onlyAvailable,
                        }))}
                      >
                        仅看可用 ({groupAvailable})
                      </button>
                    )}
                    {profile.groups.length > 1 && (
                      <Button
                        size="sm"
                        disabled={disabled || testing || group.nodes.length === 0}
                        onClick={() => handleTestGroup(group.name)}
                      >
                        测试此组
                      </Button>
                    )}
                  </div>
                )}

                {visibleNodes.length === 0 ? (
                  <p className="hg-proxy-node-empty">{testing ? "正在测试节点…" : "暂无可用节点"}</p>
                ) : (
                  <div className="hg-proxy-node-list" role="group" aria-label={`${group.name} 节点列表`}>
                    {visibleNodes.map(node => {
                      const result = results[node];
                      const isTesting = testingNodes.has(node);
                      const isSelected = selected === node;
                      const state = isTesting ? "testing" : result ? (result.ok ? "ok" : "fail") : "idle";
                      const metric = isTesting
                        ? null
                        : result
                          ? result.ok && result.ms !== undefined
                            ? `${result.ms} ms`
                            : result.error || "不可用"
                          : "—";
                      return (
                        <button
                          key={node}
                          type="button"
                          className="hg-proxy-node-item"
                          aria-pressed={isSelected}
                          data-selected={isSelected ? "true" : undefined}
                          data-state={state}
                          disabled={disabled}
                          onClick={() => onSelectNode(group.name, node)}
                        >
                          <span className="hg-proxy-node-name">
                            {isSelected && <ICheck size={13}/>}
                            <span>{node}</span>
                          </span>
                          <span className="hg-proxy-node-metric" data-tier={isTesting ? "idle" : latencyTier(result)}>
                            {isTesting ? <LoadingSpinner size={12}/> : metric}
                          </span>
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>
            )}
          </div>
        );
      })}
    </section>
  );
}
