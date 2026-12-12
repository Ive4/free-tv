import { useCallback, useEffect, useRef, useState } from "react";
import { Button, SegmentedControl } from "../components/ui";
import { LoadingSpinner } from "../components/LoadingStatus";
import {
  pluginError,
  type ImportComparison,
  type InstalledSummary,
  type ProbeCompareResult,
  type ProbeSideCheck,
} from "./client";
import { SourceCheckLabel } from "./sourceGroups";
import { useHost } from "./HostContext";
import { usePluginRequests } from "./usePluginRequests";

const statusLabels: Record<InstalledSummary["status"], string> = {
  ready: "已就绪",
  unloaded: "待加载",
  failed: "运行失败",
  incompatible: "不兼容",
  disabled: "已停用",
};

function formatBytes(bytes: number) {
  if (bytes < 1024) return `${bytes} B`;
  return `${(bytes / 1024).toFixed(1)} KiB`;
}

function ProbeSideCard({
  title,
  kind,
  side,
  sourceInvalid,
}: {
  title: string;
  kind: "source" | "resolver";
  side: ProbeSideCheck;
  sourceInvalid?: boolean;
}) {
  return (
    <div className="import-compare-card">
      <div className="import-compare-card-head">
        <strong>{title}</strong>
        <span>v{side.version}</span>
      </div>
      <div className="import-compare-badges">
        {sourceInvalid && <span className="source-check-label" data-state="unavailable">已标无效</span>}
        {kind === "source" && side.check ? (
          <SourceCheckLabel check={side.check} />
        ) : (
          <span
            className="source-check-label"
            data-state={side.status === "ready" ? "available" : side.status === "disabled" ? "unchecked" : "unavailable"}
          >
            {statusLabels[side.status]}
          </span>
        )}
        {side.durationMs > 0 && !side.check && <span className="hpp-muted">{side.durationMs}ms</span>}
      </div>
      {side.check?.reason && <p className="import-compare-note">{side.check.reason}</p>}
      {side.error && <p className="hpp-danger import-compare-note">{side.error.message}</p>}
      {side.check?.evidence && side.check.evidence.length > 0 && (
        <ul className="import-compare-evidence">
          {side.check.evidence.slice(0, 3).map((ev, index) => (
            <li key={index} className={ev.ok ? "hpp-muted" : "hpp-danger"}>
              {ev.label}：{ev.message}
            </li>
          ))}
        </ul>
      )}
      {kind === "resolver" && side.matches && side.matches.length > 0 && (
        <p className="import-compare-note">匹配规则：{side.matches.join("、")}</p>
      )}
    </div>
  );
}

export default function ImportComparePanel({
  token,
  itemKey,
  name,
  candidateVersion,
  installedVersion,
  installedSummary,
  initialMode = "diff",
  busy = false,
  onConfirmDowngrade,
  onDismiss,
  onInstalledChecked,
  onClose,
}: {
  token: string;
  itemKey: string;
  name: string;
  candidateVersion?: string;
  installedVersion?: string;
  installedSummary?: InstalledSummary;
  initialMode?: "diff" | "probe";
  busy?: boolean;
  onConfirmDowngrade?: () => void;
  onDismiss?: () => void;
  onInstalledChecked?: () => Promise<void> | void;
  onClose: () => void;
}) {
  const { prefs } = useHost();
  const request = usePluginRequests();
  const [mode, setMode] = useState<"diff" | "probe">(initialMode);
  const [comparison, setComparison] = useState<ImportComparison | null>(null);
  const [probe, setProbe] = useState<ProbeCompareResult | null>(null);
  const [loadingDiff, setLoadingDiff] = useState(false);
  const [loadingProbe, setLoadingProbe] = useState(false);
  const [diffError, setDiffError] = useState("");
  const [probeError, setProbeError] = useState("");
  const onInstalledCheckedRef = useRef(onInstalledChecked);
  onInstalledCheckedRef.current = onInstalledChecked;
  const hasInstalledCheckRef = useRef(Boolean(installedSummary?.sourceCheck));
  hasInstalledCheckRef.current = Boolean(installedSummary?.sourceCheck);
  const timeoutSecRef = useRef(prefs.sourceCheckTimeoutSec);
  timeoutSecRef.current = prefs.sourceCheckTimeoutSec;
  const fetchedDiffRef = useRef("");
  const fetchedProbeRef = useRef("");

  const loadDiff = useCallback(async () => {
    setLoadingDiff(true);
    setDiffError("");
    try {
      const next = await request<ImportComparison>("distribution.compare", { token, key: itemKey });
      setComparison(next);
    } catch (error) {
      if ((error as { code?: string } | null)?.code !== "CANCELLED") {
        setDiffError(pluginError(error));
      }
    } finally {
      setLoadingDiff(false);
    }
  }, [itemKey, request, token]);

  const runProbe = useCallback(
    async (recheckInstalled = false) => {
      setLoadingProbe(true);
      setProbeError("");
      try {
        const next = await request<ProbeCompareResult>("distribution.probeCompare", {
          token,
          key: itemKey,
          timeoutSec: timeoutSecRef.current,
          recheckInstalled,
        });
        setProbe(next);
        if (recheckInstalled || (!hasInstalledCheckRef.current && next.kind === "source")) {
          await onInstalledCheckedRef.current?.();
        }
      } catch (error) {
        if ((error as { code?: string } | null)?.code !== "CANCELLED") {
          setProbeError(pluginError(error));
        }
      } finally {
        setLoadingProbe(false);
      }
    },
    [itemKey, request, token],
  );

  useEffect(() => {
    fetchedDiffRef.current = "";
    fetchedProbeRef.current = "";
    setComparison(null);
    setProbe(null);
    setDiffError("");
    setProbeError("");
    return () => {
      fetchedDiffRef.current = "";
      fetchedProbeRef.current = "";
      request.cancelAll();
    };
  }, [itemKey, request, token]);

  useEffect(() => {
    setMode(initialMode);
    const id = `${token}:${itemKey}`;
    if (initialMode === "probe") {
      if (fetchedProbeRef.current !== id) {
        fetchedProbeRef.current = id;
        void runProbe(false);
      }
    } else if (fetchedDiffRef.current !== id) {
      fetchedDiffRef.current = id;
      void loadDiff();
    }
  }, [initialMode, itemKey, loadDiff, runProbe, token]);

  const switchMode = (next: "diff" | "probe") => {
    setMode(next);
    const id = `${token}:${itemKey}`;
    if (next === "diff" && fetchedDiffRef.current !== id) {
      fetchedDiffRef.current = id;
      void loadDiff();
    }
    if (next === "probe" && fetchedProbeRef.current !== id) {
      fetchedProbeRef.current = id;
      void runProbe(false);
    }
  };

  const activeInstalled = comparison?.installed ?? installedSummary;
  const displayInstalledVer = comparison?.installedVersion ?? installedVersion ?? activeInstalled?.version;
  const displayCandidateVer = comparison?.candidateVersion ?? candidateVersion;

  return (
    <div className="import-compare-panel" aria-label={`${name} 对比详情`}>
      <div className="import-compare-head">
        <div>
          <strong>{name}</strong>
          <span className="hpp-muted">
            {displayInstalledVer ? `已安装 v${displayInstalledVer}` : "已安装版本"}
            {displayCandidateVer ? ` · 待导入 v${displayCandidateVer}` : ""}
          </span>
        </div>
        <SegmentedControl
          label="对比视图"
          value={mode}
          onChange={switchMode}
          options={[
            { value: "diff", label: "静态差异" },
            { value: "probe", label: "隔离试测" },
          ]}
        />
      </div>

      {mode === "diff" && (
        <div className="import-compare-body">
          {loadingDiff && (
            <div className="import-compare-loading">
              <LoadingSpinner size={14} />
              <span>正在对比元信息与代码差异…</span>
              <Button size="sm" onClick={request.cancelAll}>取消</Button>
            </div>
          )}
          {diffError && <div className="hpp-error" role="alert">{diffError}</div>}
          {comparison && (
            <>
              <div className="import-compare-banner" data-tone={comparison.recommendation}>
                <ul>
                  {comparison.reasons.map((reason, index) => (
                    <li key={index}>{reason}</li>
                  ))}
                </ul>
              </div>

              <div className="import-compare-columns">
                <div className="import-compare-card">
                  <div className="import-compare-card-head">
                    <strong>当前已安装</strong>
                    <span>v{comparison.installedVersion}</span>
                  </div>
                  <div className="import-compare-badges">
                    <span
                      className="source-check-label"
                      data-state={
                        comparison.installed.sourceInvalid || comparison.installed.status === "failed" || comparison.installed.status === "incompatible"
                          ? "unavailable"
                          : comparison.installed.status === "ready"
                            ? "available"
                            : "unchecked"
                      }
                    >
                      {comparison.installed.sourceInvalid ? "已标无效" : statusLabels[comparison.installed.status]}
                    </span>
                    {comparison.installed.sourceCheck && <SourceCheckLabel check={comparison.installed.sourceCheck} />}
                    {comparison.installed.hasSiteOverride && <span className="source-check-label" data-state="unchecked">已改站点</span>}
                    {comparison.installed.imageRuleCount > 0 && <span className="source-check-label" data-state="unchecked">图片规则 {comparison.installed.imageRuleCount}</span>}
                  </div>
                  {comparison.installed.originLocation && (
                    <small className="import-compare-origin">{comparison.installed.originLocation}</small>
                  )}
                </div>

                <div className="import-compare-card">
                  <div className="import-compare-card-head">
                    <strong>待导入版本</strong>
                    <span>v{comparison.candidateVersion}</span>
                  </div>
                  <div className="import-compare-badges">
                    <span
                      className="source-check-label"
                      data-state={comparison.installed.sameOrigin ? "available" : "review"}
                    >
                      {comparison.installed.sameOrigin ? "同来源" : "不同来源"}
                    </span>
                    {comparison.sameCode ? (
                      <span className="source-check-label" data-state="available">代码完全一致</span>
                    ) : (
                      <span className="source-check-label" data-state="unchecked">
                        {formatBytes(comparison.codeSizeInstalled)} → {formatBytes(comparison.codeSizeCandidate)}
                      </span>
                    )}
                  </div>
                  <small className="import-compare-origin">{comparison.candidateOrigin}</small>
                </div>
              </div>

              {comparison.metaChanges.length > 0 && (
                <div className="import-compare-section">
                  <h4>元信息变化</h4>
                  <ul className="import-compare-meta">
                    {comparison.metaChanges.map(change => (
                      <li key={change.field}>
                        <span>{change.label}</span>
                        <code>{change.installed} → {change.candidate}</code>
                      </li>
                    ))}
                  </ul>
                </div>
              )}

              {(comparison.hostChanges.added.length > 0 || comparison.hostChanges.removed.length > 0) && (
                <div className="import-compare-section">
                  <h4>脚本涉及地址变化（保留共同 {comparison.hostChanges.commonCount} 个）</h4>
                  <div className="import-compare-hosts">
                    {comparison.hostChanges.added.map(host => (
                      <span key={`add:${host}`} className="import-host-tag is-add">+ {host}</span>
                    ))}
                    {comparison.hostChanges.removed.map(host => (
                      <span key={`rem:${host}`} className="import-host-tag is-remove">- {host}</span>
                    ))}
                  </div>
                </div>
              )}

              {comparison.diff.minified ? (
                <p className="import-compare-note">
                  脚本已压缩或超过 2500 行（{formatBytes(comparison.codeSizeInstalled)} → {formatBytes(comparison.codeSizeCandidate)}），已跳过逐行差异计算。
                </p>
              ) : comparison.diff.addedLines === 0 && comparison.diff.removedLines === 0 ? (
                <p className="import-compare-note">源码文本无行级差异。</p>
              ) : (
                <details className="import-compare-diff" open={comparison.diff.lines.length <= 40}>
                  <summary>
                    源码行级差异（+{comparison.diff.addedLines} / -{comparison.diff.removedLines} 行{comparison.diff.truncated ? " · 已截断" : ""}）
                  </summary>
                  <pre>
                    {comparison.diff.lines.map((line, index) => (
                      <div key={index} className={`diff-line is-${line.kind}`}>
                        <span>{line.kind === "add" ? "+" : line.kind === "remove" ? "-" : " "}</span>
                        <code>{line.text}</code>
                      </div>
                    ))}
                  </pre>
                </details>
              )}
            </>
          )}
        </div>
      )}

      {mode === "probe" && (
        <div className="import-compare-body">
          {loadingProbe && (
            <div className="import-compare-loading">
              <LoadingSpinner size={14} />
              <span>正在隔离沙箱中试测待导入版本…</span>
              <Button size="sm" onClick={request.cancelAll}>取消试测</Button>
            </div>
          )}
          {probeError && <div className="hpp-error" role="alert">{probeError}</div>}
          {probe && (
            <>
              <div
                className="import-compare-banner"
                data-tone={
                  probe.verdict === "prefer_candidate"
                    ? "consider"
                    : probe.verdict === "prefer_installed"
                      ? "keep"
                      : "neutral"
                }
              >
                <strong>{probe.verdictMessage}</strong>
                <p className="import-compare-note">{probe.sandboxNote}</p>
              </div>
              <div className="import-compare-columns">
                <ProbeSideCard
                  title="当前已安装"
                  kind={probe.kind}
                  side={probe.installed}
                  sourceInvalid={activeInstalled?.sourceInvalid}
                />
                <ProbeSideCard
                  title="待导入（隔离沙箱）"
                  kind={probe.kind}
                  side={probe.candidate}
                />
              </div>
              <div className="import-compare-probe-tools">
                <Button size="sm" disabled={busy || loadingProbe} onClick={() => void runProbe(true)}>
                  重测当前版
                </Button>
              </div>
            </>
          )}
        </div>
      )}

      <div className="import-compare-footer">
        {onConfirmDowngrade && (
          <Button variant="primary" size="sm" disabled={busy || loadingProbe} onClick={onConfirmDowngrade}>
            确认降级覆盖
          </Button>
        )}
        {onDismiss && (
          <Button size="sm" disabled={busy || loadingProbe} onClick={onDismiss}>
            保留当前版本
          </Button>
        )}
        <Button size="sm" onClick={onClose}>收起</Button>
      </div>
    </div>
  );
}
