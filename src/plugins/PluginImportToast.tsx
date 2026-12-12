import { useEffect, useState } from "react";
import { IClose } from "../icons";
import type { ImportResult } from "./usePluginImport";
import { Button, IconButton } from "../components/ui";
import { GlassCard } from "../components/liquid-glass/glass-card";
import { FREETV_DIALOG_OPTICS, useGlassPreferences } from "../components/liquidGlassSupport";

export default function PluginImportToast({ result, onView }: { result: ImportResult | null; onView: (id: string) => void }) {
  const { theme } = useGlassPreferences();
  const [dismissed, setDismissed] = useState<string>();
  const id = result?.id;
  useEffect(() => {
    if (!id) return;
    const timeout = window.setTimeout(() => setDismissed(id), 8000);
    return () => window.clearTimeout(timeout);
  }, [id]);

  const visible = result && dismissed !== id;
  const actionLabel = result?.stage === "complete"
    ? (result.retry ? "去重试" : result.downgrade ? "去确认" : "查看")
    : "查看";
  const content = <>
    <div role="status">
      {visible && (result.stage === "failed" ? <>
        <strong>插件导入失败</strong>
        <p>{result.message}</p>
      </> : <>
        <strong>{result.retryError ? "插件重试失败" : "插件导入完成"}</strong>
        <p>{result.retryError || <>成功 {result.succeeded} 项 · 失败 {result.failed} 项{result.downgradePending > 0 && ` · 待确认降级 ${result.downgradePending} 项`}{result.cancelled > 0 && ` · 已取消 ${result.cancelled} 项`}</>}</p>
      </>)}
    </div>
    {visible && <>
      <Button size="sm" className="hpp-import-toast-action" onClick={() => { onView(result.id); setDismissed(result.id); }}>
        {actionLabel}
      </Button>
      <IconButton size="sm" className="hpp-import-toast-close" aria-label="关闭导入通知" onClick={() => setDismissed(result.id)}><IClose size={16}/></IconButton>
    </>}
  </>;
  return <div className="hpp-import-notification">
    {visible ? <GlassCard as="div" blur={10} tint={theme === "dark" ? 0.74 : 0.88} optics={FREETV_DIALOG_OPTICS} className="hpp-import-toast a-toast">
      {content}
    </GlassCard> : <div>{content}</div>}
  </div>;
}
