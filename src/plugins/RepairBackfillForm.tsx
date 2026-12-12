import { useEffect, useRef, useState } from "react";
import { Checkbox } from "../components/liquid-glass/controls/Checkbox";
import { useGlassPreferences } from "../components/liquidGlassSupport";
import { Button } from "../components/ui";
import { IRefresh } from "../icons";
import {
  pluginError,
  type InstalledPlugin,
  type RepairApplyResult,
  type RepairPreviewResult,
} from "./client";
import type { usePluginRequests } from "./usePluginRequests";
import "./repair-backfill.css";

export type RepairBackfillOp = "preview" | "apply" | "restore";

const repairModeLabels: Record<RepairPreviewResult["mode"], string> = {
  "repair-rules": "通用规则修复",
  "code-patch": "源码补丁",
  "full-source": "完整源码",
  "kazumi-rule": "Kazumi 规则",
};

export function isCancelledPluginError(error: unknown): boolean {
  return Boolean(error && typeof error === "object" && "code" in error && error.code === "CANCELLED");
}

export async function copyText(text: string) {
  if (navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text);
      return;
    } catch {
      // Fall back to a hidden textarea when Clipboard API is restricted.
    }
  }
  const area = document.createElement("textarea");
  area.value = text;
  area.setAttribute("readonly", "");
  area.style.position = "fixed";
  area.style.opacity = "0";
  document.body.appendChild(area);
  area.select();
  const ok = document.execCommand("copy");
  document.body.removeChild(area);
  if (!ok) throw new Error("剪贴板写入失败，请手动复制");
}

export default function RepairBackfillForm({
  plugin,
  request,
  busy,
  pendingOp,
  onPendingOp,
  onBeforeMutate,
  onApplied,
  onRestored,
  onError,
  onClearFeedback,
  inlineError,
  autoFocus = false,
  className = "plugin-repair-drawer",
}: {
  plugin: InstalledPlugin;
  request: ReturnType<typeof usePluginRequests>;
  busy: boolean;
  pendingOp: string | null;
  onPendingOp: (op: RepairBackfillOp | null) => void;
  onBeforeMutate?: () => void;
  onApplied: (result: RepairApplyResult) => Promise<void> | void;
  onRestored: (plugin: InstalledPlugin) => Promise<void> | void;
  onError: (message: string) => void;
  onClearFeedback?: () => void;
  inlineError?: string;
  autoFocus?: boolean;
  className?: string;
}) {
  const { theme } = useGlassPreferences();
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const [repairInput, setRepairInput] = useState("");
  const [preview, setPreview] = useState<RepairPreviewResult | null>(null);
  const [allowDowngrade, setAllowDowngrade] = useState(false);
  const [downgradePrompt, setDowngradePrompt] = useState<string | null>(null);

  useEffect(() => {
    if (autoFocus) textareaRef.current?.focus();
  }, [autoFocus]);

  const handlePreview = async () => {
    if (!repairInput.trim() || busy) return;
    onPendingOp("preview");
    onClearFeedback?.();
    try {
      const res = await request<RepairPreviewResult>("repair.preview", {
        id: plugin.meta.id,
        input: repairInput,
      });
      setPreview(res);
      setDowngradePrompt(null);
    } catch (failure) {
      setPreview(null);
      if (!isCancelledPluginError(failure)) onError(pluginError(failure));
    } finally {
      onPendingOp(null);
    }
  };

  const handleApply = async () => {
    if (!repairInput.trim() || busy) return;
    onBeforeMutate?.();
    onPendingOp("apply");
    onClearFeedback?.();
    try {
      const res = await request<RepairApplyResult>("repair.apply", {
        id: plugin.meta.id,
        input: repairInput,
        allowDowngrade,
      });
      setRepairInput("");
      setPreview(null);
      setAllowDowngrade(false);
      setDowngradePrompt(null);
      await onApplied(res);
    } catch (failure) {
      if (!isCancelledPluginError(failure)) {
        const details = (failure as { details?: { reason?: unknown; installedVersion?: unknown; candidateVersion?: unknown } } | null)?.details;
        if (details?.reason === "downgrade") {
          const cand = typeof details.candidateVersion === "string" ? `v${details.candidateVersion}` : "目标版本";
          const inst = typeof details.installedVersion === "string" ? `v${details.installedVersion}` : "当前版本";
          setDowngradePrompt(`${cand} 低于 ${inst}，请勾选下方确认降级后再点「应用」`);
        }
        onError(pluginError(failure));
      }
    } finally {
      onPendingOp(null);
    }
  };

  const handleRestore = async () => {
    if (busy) return;
    onBeforeMutate?.();
    onPendingOp("restore");
    onClearFeedback?.();
    try {
      const restored = await request<InstalledPlugin>("restore", { id: plugin.meta.id });
      setPreview(null);
      setAllowDowngrade(false);
      setDowngradePrompt(null);
      await onRestored(restored);
    } catch (failure) {
      if (!isCancelledPluginError(failure)) onError(pluginError(failure));
    } finally {
      onPendingOp(null);
    }
  };

  return (
    <div className={className}>
      <textarea
        ref={textareaRef}
        className="plugin-repair-textarea"
        aria-label="AI 修复方案或源码"
        placeholder="粘贴 AI 返回的完整回复、freetv-repair / freetv-patch JSON 或完整插件代码"
        value={repairInput}
        disabled={busy}
        rows={5}
        onChange={event => {
          setRepairInput(event.target.value);
          setPreview(null);
          setDowngradePrompt(null);
        }}
      />
      <div className="plugin-repair-actions">
        <Button
          size="sm"
          loading={pendingOp === "preview"}
          disabled={busy || !repairInput.trim()}
          onClick={() => void handlePreview()}
        >
          预览
        </Button>
        <Button
          variant="primary"
          size="sm"
          loading={pendingOp === "apply"}
          disabled={busy || !repairInput.trim()}
          onClick={() => void handleApply()}
        >
          应用
        </Button>
        {plugin.canRestore && (
          <Button
            size="sm"
            loading={pendingOp === "restore"}
            disabled={busy}
            onClick={() => void handleRestore()}
          >
            {pendingOp !== "restore" && <IRefresh size={14} />}
            恢复旧版
          </Button>
        )}
      </div>
      {preview && (
        <div className="plugin-repair-preview" role="status">
          <strong>
            {repairModeLabels[preview.mode]}
            {preview.newVersion ? ` · v${preview.newVersion}` : ""}
          </strong>
          <ul>
            {preview.changes.map((change, index) => (
              <li key={index}>{change}</li>
            ))}
          </ul>
          {preview.warnings?.map((warning, index) => (
            <p key={index} className="plugin-repair-warning">{warning}</p>
          ))}
          {preview.needsDowngradeConfirm && (
            <label className="plugin-repair-downgrade">
              <Checkbox
                size="sm"
                theme={theme}
                checked={allowDowngrade}
                disabled={busy}
                onChange={setAllowDowngrade}
              />
              <span>允许降级版本</span>
            </label>
          )}
        </div>
      )}
      {!preview && downgradePrompt && (
        <div className="plugin-repair-preview" role="status">
          <p className="plugin-repair-warning">{downgradePrompt}</p>
          <label className="plugin-repair-downgrade">
            <Checkbox
              size="sm"
              theme={theme}
              checked={allowDowngrade}
              disabled={busy}
              onChange={setAllowDowngrade}
            />
            <span>允许降级版本</span>
          </label>
        </div>
      )}
      {inlineError && (
        <div className="hpp-error" role="alert">
          {inlineError}
        </div>
      )}
    </div>
  );
}
