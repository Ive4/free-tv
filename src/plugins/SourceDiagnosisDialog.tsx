import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { registerBackHandler } from "../back";
import { GlassCard } from "../components/liquid-glass/glass-card";
import { FREETV_DIALOG_OPTICS, useGlassPreferences } from "../components/liquidGlassSupport";
import { Button, GlassNativeSelect, IconButton } from "../components/ui";
import { LoadingSpinner } from "../components/LoadingStatus";
import { IClose, IRestore, ISparkF } from "../icons";
import {
  pluginError,
  type AiPromptResult,
  type InstalledPlugin,
  type PluginProxyMode,
  type SourceCheck,
} from "./client";
import { useHost } from "./HostContext";
import { PlaybackDiagnosisView } from "./PlaybackDiagnosisView";
import RepairBackfillForm, {
  copyText,
  isCancelledPluginError,
  type RepairBackfillOp,
} from "./RepairBackfillForm";
import { SourceCheckLabel, SourceTypeLabel, sourceType } from "./sourceGroups";
import { usePluginRequests } from "./usePluginRequests";
import { canCheckSource } from "./useSourceChecks";
import "./source-diagnosis.css";

export interface SourceDiagnosisContext {
  scene: string;
  error?: string;
  onRetry?: () => void;
}

interface SiteProbeResult {
  url: string;
  ok: boolean;
  latencyMs: number;
  status?: number;
  error?: string;
  finalUrl?: string;
  redirectedOrigin?: string;
  redirectStatus?: number;
  applied?: boolean;
  plugin?: InstalledPlugin;
}

function formatSiteStatus(probe: SiteProbeResult | null, running: boolean): string {
  if (running && !probe) return "探测中…";
  if (!probe) return "未探测";
  if (probe.redirectedOrigin) {
    return `检测到跳转至 ${probe.redirectedOrigin}（HTTP ${probe.redirectStatus ?? ""}）${probe.applied ? "，已自动应用" : ""}`;
  }
  if (probe.ok) {
    return `站点可达${probe.status ? ` · HTTP ${probe.status}` : ""} · ${probe.latencyMs} ms`;
  }
  return `站点不可达 · ${probe.error || (probe.status ? `HTTP ${probe.status}` : "连接失败")}`;
}

export default function SourceDiagnosisDialog({
  plugin,
  context,
  marking,
  onClose,
  onManage,
  onMarkInvalid,
}: {
  plugin: InstalledPlugin;
  context?: SourceDiagnosisContext;
  marking?: boolean;
  onClose: () => void;
  onManage?: (id: string) => void;
  onMarkInvalid?: () => void;
}) {
  const { theme } = useGlassPreferences();
  const { plugins, prefs, reload } = useHost();
  const livePlugin = plugins.find(item => item.meta.id === plugin.meta.id) ?? plugin;
  // Keep request hook above mount effects so StrictMode remount sets mounted=true before calls start.
  const request = usePluginRequests();

  const dialogRef = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  const epochRef = useRef(0);
  const retryOnCloseRef = useRef(false);
  const initialRevisionRef = useRef(plugin.revision);

  const [running, setRunning] = useState(true);
  const [stopped, setStopped] = useState(false);
  const [checkResult, setCheckResult] = useState<SourceCheck | null>(null);
  const [siteProbe, setSiteProbe] = useState<SiteProbeResult | null>(null);
  const [logs, setLogs] = useState<unknown[] | null>(null);
  const [runError, setRunError] = useState("");
  const [actionOp, setActionOp] = useState<"site" | "proxy" | "prompt" | RepairBackfillOp | null>(null);
  const actionBusy = actionOp !== null;
  const [actionError, setActionError] = useState("");
  const [actionNotice, setActionNotice] = useState("");
  const [showBackfill, setShowBackfill] = useState(false);
  const [repairError, setRepairError] = useState("");

  const handleClose = useCallback(() => {
    const shouldRetry = retryOnCloseRef.current && livePlugin.revision === initialRevisionRef.current;
    retryOnCloseRef.current = false;
    onClose();
    if (shouldRetry) context?.onRetry?.();
  }, [context, livePlugin.revision, onClose]);

  const handleCloseRef = useRef(handleClose);
  handleCloseRef.current = handleClose;

  useLayoutEffect(() => {
    const dialog = dialogRef.current!;
    const opener = document.activeElement;
    dialog.showModal();
    const unregister = registerBackHandler(() => {
      handleCloseRef.current();
      return true;
    }, 30);
    return () => {
      unregister();
      dialog.close();
      if (opener instanceof HTMLElement && opener.isConnected) {
        opener.focus({ preventScroll: true });
      }
    };
  }, []);

  const runDiagnosis = useCallback(async (targetPlugin: InstalledPlugin, keepNotice = false) => {
    const epoch = ++epochRef.current;
    request.cancelAll();
    setRunning(true);
    setStopped(false);
    setRunError("");
    setActionError("");
    setRepairError("");
    if (!keepNotice) setActionNotice("");
    setCheckResult(null);
    setSiteProbe(null);
    setLogs(null);

    const effectiveSite = targetPlugin.siteOverride?.url || targetPlugin.endpoint?.url || targetPlugin.siteBaseUrl || "";
    const effectiveQuery = targetPlugin.sourceCheckQuery?.trim() || prefs.sourceCheckDefaultQuery.trim() || undefined;
    const shouldDetectSite = Boolean(effectiveSite);
    const shouldCheckSource = canCheckSource(targetPlugin);

    let siteResult: SiteProbeResult | null = null;
    let checkCancelled = false;
    let localError = "";

    const detectTask = shouldDetectSite
      ? request<SiteProbeResult>("site.detect", { id: targetPlugin.meta.id })
        .then(result => {
          if (epochRef.current !== epoch) return;
          siteResult = result;
          setSiteProbe(result);
        })
        .catch(failure => {
          if (epochRef.current !== epoch || isCancelledPluginError(failure)) return;
          localError ||= pluginError(failure);
        })
      : Promise.resolve();

    const checkTask = shouldCheckSource
      ? request<{ revision: string; check: SourceCheck }>("source.check", {
        id: targetPlugin.meta.id,
        query: effectiveQuery,
        timeoutSec: prefs.sourceCheckTimeoutSec,
      })
        .then(result => {
          if (epochRef.current !== epoch) return;
          setCheckResult(result.check);
        })
        .catch(failure => {
          if (epochRef.current !== epoch) return;
          if (isCancelledPluginError(failure)) {
            checkCancelled = true;
            return;
          }
          localError ||= pluginError(failure);
        })
      : Promise.resolve();

    await Promise.all([detectTask, checkTask]);
    if (epochRef.current !== epoch) return;

    // Re-run source.check when site.detect auto-applied a redirect and invalidated the previous revision.
    if (siteResult && (siteResult as SiteProbeResult).applied && checkCancelled && shouldCheckSource) {
      const updatedPlugin = (siteResult as SiteProbeResult).plugin ?? targetPlugin;
      if (canCheckSource(updatedPlugin)) {
        await request<{ revision: string; check: SourceCheck }>("source.check", {
          id: updatedPlugin.meta.id,
          query: updatedPlugin.sourceCheckQuery?.trim() || prefs.sourceCheckDefaultQuery.trim() || undefined,
          timeoutSec: prefs.sourceCheckTimeoutSec,
        })
          .then(result => {
            if (epochRef.current !== epoch) return;
            setCheckResult(result.check);
          })
          .catch(failure => {
            if (epochRef.current !== epoch || isCancelledPluginError(failure)) return;
            localError ||= pluginError(failure);
          });
      }
    }
    if (epochRef.current !== epoch) return;

    await reload().catch(() => {});
    if (epochRef.current !== epoch) return;

    const recentLogs = await request<unknown[]>("logs", { id: targetPlugin.meta.id })
      .then(entries => entries.slice(-20))
      .catch(() => [] as unknown[]);
    if (epochRef.current !== epoch) return;

    setLogs(recentLogs);
    if (localError) setRunError(localError);
    setRunning(false);
  }, [prefs.sourceCheckDefaultQuery, prefs.sourceCheckTimeoutSec, reload, request]);

  useEffect(() => {
    void runDiagnosis(plugin);
    return () => {
      epochRef.current++;
      request.cancelAll();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const stopDiagnosis = () => {
    if (!running) return;
    epochRef.current++;
    request.cancelAll();
    setRunning(false);
    setStopped(true);
  };

  const handleApplyDetected = async () => {
    if (actionBusy) return;
    epochRef.current++;
    request.cancelAll();
    setRunning(false);
    setStopped(false);
    setActionOp("site");
    setActionError("");
    setActionNotice("");
    try {
      const updated = await request<InstalledPlugin>("site.applyDetected", { id: livePlugin.meta.id });
      retryOnCloseRef.current = true;
      await reload();
      const targetSite = updated.siteOverride?.url || updated.endpoint?.url || "";
      setActionNotice(targetSite ? `已切换站点至 ${targetSite}` : "已应用新站点");
      void runDiagnosis(updated, true);
    } catch (failure) {
      if (!isCancelledPluginError(failure)) setActionError(pluginError(failure));
    } finally {
      setActionOp(null);
    }
  };

  const handleProxyChange = async (mode: PluginProxyMode) => {
    if (actionBusy || mode === livePlugin.proxyMode) return;
    epochRef.current++;
    request.cancelAll();
    setRunning(false);
    setStopped(false);
    setActionOp("proxy");
    setActionError("");
    setActionNotice("");
    try {
      const updated = await request<InstalledPlugin>("proxy.plugin.set", {
        id: livePlugin.meta.id,
        mode,
      });
      retryOnCloseRef.current = true;
      await reload();
      setActionNotice("代理设置已保存");
      void runDiagnosis(updated, true);
    } catch (failure) {
      if (!isCancelledPluginError(failure)) setActionError(pluginError(failure));
    } finally {
      setActionOp(null);
    }
  };

  const handleCopyPrompt = async () => {
    if (actionBusy) return;
    setActionOp("prompt");
    setActionError("");
    setActionNotice("");
    try {
      const siteSummary = siteProbe
        ? siteProbe.redirectedOrigin
          ? `站点探测跳转到 ${siteProbe.redirectedOrigin}（HTTP ${siteProbe.redirectStatus ?? ""}）`
          : siteProbe.ok
            ? displayCheck && displayCheck.state !== "available"
              ? `站点首页返回 HTTP ${siteProbe.status ?? 200}（${siteProbe.latencyMs}ms，但来源抽查失败，首页可达不代表 API 接口可用）`
              : `站点探测可达（HTTP ${siteProbe.status ?? 200}，${siteProbe.latencyMs}ms）`
            : `站点探测失败（${siteProbe.error || `HTTP ${siteProbe.status ?? "unknown"}`}）`
        : "";
      const problem = [
        context?.scene ? `触发场景：${context.scene}` : "",
        context?.error ? `页面异常：${context.error}` : "",
        siteSummary,
      ]
        .filter(Boolean)
        .join("；");
      const res = await request<AiPromptResult>("plugin.aiPrompt", {
        id: livePlugin.meta.id,
        problem: problem || undefined,
        includeSource: true,
      });
      await copyText(res.prompt);
      setActionNotice(res.truncated ? "已复制 AI 提示词（源码已截断）" : "已复制 AI 提示词");
    } catch (failure) {
      if (!isCancelledPluginError(failure)) setActionError(pluginError(failure));
    } finally {
      setActionOp(null);
    }
  };

  const effectiveSite = livePlugin.siteOverride?.url || livePlugin.endpoint?.url || livePlugin.siteBaseUrl || "";
  const displayCheck = checkResult ?? livePlugin.sourceCheck;
  const imageDiagnostics = livePlugin.imageDiagnostics;
  const displayedError = livePlugin.error?.message || runError || actionError;

  return (
    <dialog
      ref={dialogRef}
      className="hg-settings-dialog source-diagnosis-dialog"
      aria-labelledby={titleId}
      onCancel={event => {
        event.preventDefault();
        handleClose();
      }}
      onClick={event => {
        if (event.target === event.currentTarget) handleClose();
      }}
    >
      <GlassCard
        as="div"
        blur={12}
        tint={theme === "dark" ? 0.8 : 0.9}
        optics={FREETV_DIALOG_OPTICS}
        className="hg-dialog-glass-frame source-diagnosis-frame"
      >
        <header className="source-diagnosis-header">
          <div className="source-diagnosis-title">
            <h2 id={titleId}>片源诊断</h2>
            <div className="source-diagnosis-meta">
              <strong>{livePlugin.meta.name}</strong>
              <span>v{livePlugin.meta.version}</span>
              <SourceTypeLabel type={sourceType(livePlugin)} />
            </div>
          </div>
          <IconButton size="sm" aria-label="关闭诊断" onClick={handleClose}>
            <IClose size={16} />
          </IconButton>
        </header>

        <div className="hg-dialog-scroll source-diagnosis-body">
          {(context?.scene || context?.error) && (
            <p className="source-diagnosis-context">
              {context.scene}
              {context.scene && context.error ? " · " : ""}
              {context.error}
            </p>
          )}

          <div className="source-diagnosis-summary" role="status">
            <div>
              <div className="source-diagnosis-badges">
                {running ? (
                  <span className="source-check-label" data-state="running"><LoadingSpinner size={12} />正在诊断…</span>
                ) : stopped && !displayCheck ? (
                  <span className="source-check-label" data-state="review">已停止诊断</span>
                ) : displayCheck ? (
                  <>
                    <SourceCheckLabel check={displayCheck} />
                    {displayCheck.networkError && (
                      <span className="source-check-label" data-state="unavailable">网络/代理异常</span>
                    )}
                  </>
                ) : (
                  <span className="hpp-muted">未执行来源抽查</span>
                )}
              </div>
              {running ? (
                <p>正在检测站点连通性与内容取流链路…</p>
              ) : displayCheck?.reason ? (
                <p>{displayCheck.reason}</p>
              ) : displayCheck?.state === "available" ? (
                <p>来源抽查通过，其他栏目或入口可用</p>
              ) : null}
            </div>
            {running ? (
              <Button size="sm" disabled={actionBusy} onClick={stopDiagnosis}>
                停止诊断
              </Button>
            ) : (
              <Button
                variant="primary"
                size="sm"
                disabled={actionBusy}
                onClick={() => void runDiagnosis(livePlugin)}
              >
                重新诊断
              </Button>
            )}
          </div>

          {displayedError && (
            <div className="hpp-error" role="alert">
              {displayedError}
            </div>
          )}

          {actionNotice && (
            <p className="source-diagnosis-notice" role="status">
              {actionNotice}
            </p>
          )}

          <div className="source-diagnosis-network">
            {(effectiveSite || livePlugin.detectedSiteChange) && (
              <div className="source-diagnosis-site">
                <div className="source-diagnosis-site-row">
                  <strong>站点连通性</strong>
                  {effectiveSite && <code>{effectiveSite}</code>}
                </div>
                {effectiveSite && (
                  <p className="source-diagnosis-site-status">
                    {running && !siteProbe ? <span className="hg-inline-loading"><LoadingSpinner size={12} /><span>探测中…</span></span> : formatSiteStatus(siteProbe, running)}
                  </p>
                )}
                {livePlugin.detectedSiteChange && (
                  <div className="source-diagnosis-redirect">
                    <span>
                      检测到跳转：{livePlugin.detectedSiteChange.fromOrigin} → {livePlugin.detectedSiteChange.toOrigin}
                      （HTTP {livePlugin.detectedSiteChange.status}）
                    </span>
                    <Button
                      variant="primary"
                      size="sm"
                      loading={actionOp === "site"}
                      disabled={actionBusy}
                      onClick={() => void handleApplyDetected()}
                    >
                      应用新站点
                    </Button>
                  </div>
                )}
              </div>
            )}

            <label className="source-diagnosis-proxy">
              <span className="inline-flex items-center gap-1.5">代理访问{actionOp === "proxy" && <LoadingSpinner size={12} />}</span>
              <GlassNativeSelect
                aria-label="单插件代理访问"
                value={livePlugin.proxyMode}
                disabled={actionBusy}
                onChange={event => void handleProxyChange(event.target.value as PluginProxyMode)}
              >
                <option value="default">
                  跟随应用（{livePlugin.defaultProxyPolicy === "auto" ? "自动" : livePlugin.defaultProxyEnabled ? "使用默认代理" : "直连"}）
                </option>
                <option value="direct">直连</option>
                <option value="proxy">使用代理</option>
                <option value="auto">自动</option>
              </GlassNativeSelect>
            </label>
          </div>

          {imageDiagnostics?.recentFailure && (
            <p className="source-diagnosis-images">
              封面异常：成功 {imageDiagnostics.okCount} / 失败 {imageDiagnostics.failCount}
              {imageDiagnostics.summary ? ` · ${imageDiagnostics.summary}` : ""}
            </p>
          )}

          {!running && !!displayCheck?.evidence?.length && (
            <ul className="source-check-evidence" aria-label="诊断证据">
              {displayCheck.evidence.map((item, index) => (
                <li key={index}>
                  <strong>{item.label}</strong>
                  <span className="source-check-label" data-state={item.ok ? "available" : "unavailable"}>
                    {item.message}
                  </span>
                </li>
              ))}
            </ul>
          )}

          {!running && displayCheck?.diagnosis && (
            <PlaybackDiagnosisView
              key={displayCheck.diagnosis.requestId}
              diagnosis={displayCheck.diagnosis}
            />
          )}

          {logs !== null && (
            <details className="source-diagnosis-logs">
              <summary>运行日志（{logs.length}）</summary>
              {logs.length > 0 ? (
                <pre className="hpp-logs">{logs.map(entry => JSON.stringify(entry)).join("\n")}</pre>
              ) : (
                <p className="hpp-muted">暂无运行日志</p>
              )}
            </details>
          )}

          {showBackfill && (
            <section className="source-diagnosis-backfill" aria-label="回填修复">
              <div className="source-diagnosis-backfill-head">
                <strong>回填修复</strong>
              </div>
              <RepairBackfillForm
                plugin={livePlugin}
                request={request}
                busy={actionBusy}
                pendingOp={actionOp}
                onPendingOp={setActionOp}
                onBeforeMutate={() => {
                  epochRef.current++;
                  request.cancelAll();
                  setRunning(false);
                  setStopped(false);
                }}
                onApplied={async result => {
                  retryOnCloseRef.current = true;
                  await reload();
                  setActionNotice(result.summary);
                  setShowBackfill(false);
                  void runDiagnosis(result.plugin, true);
                }}
                onRestored={async restored => {
                  retryOnCloseRef.current = true;
                  await reload();
                  setActionNotice("已恢复上一可用版本");
                  setShowBackfill(false);
                  void runDiagnosis(restored, true);
                }}
                onError={setRepairError}
                onClearFeedback={() => {
                  setActionError("");
                  setActionNotice("");
                  setRepairError("");
                }}
                inlineError={repairError}
                className="source-diagnosis-backfill-form"
                autoFocus
              />
            </section>
          )}
        </div>

        <footer className="source-diagnosis-footer">
          <div className="source-diagnosis-footer-group">
            <Button size="sm" loading={actionOp === "prompt"} disabled={actionBusy} onClick={() => void handleCopyPrompt()}>
              {actionOp !== "prompt" && <IRestore size={14} />}
              复制 AI 提示词
            </Button>
            <Button
              size="sm"
              aria-expanded={showBackfill}
              disabled={actionBusy}
              onClick={() => {
                setRepairError("");
                setShowBackfill(open => !open);
              }}
            >
              <ISparkF size={14} />
              回填修复
            </Button>
            {onManage && (
              <Button
                size="sm"
                disabled={actionBusy}
                onClick={() => {
                  retryOnCloseRef.current = false;
                  onClose();
                  onManage(livePlugin.meta.id);
                }}
              >
                插件详情
              </Button>
            )}
          </div>
          <div className="source-diagnosis-footer-group">
            {!livePlugin.sourceInvalid && onMarkInvalid && (
              <Button
                size="sm"
                className="danger"
                disabled={actionBusy || marking}
                onClick={() => {
                  retryOnCloseRef.current = false;
                  onClose();
                  onMarkInvalid();
                }}
              >
                设为无效片源
              </Button>
            )}
            <Button size="sm" onClick={handleClose}>
              关闭
            </Button>
          </div>
        </footer>
      </GlassCard>
    </dialog>
  );
}
