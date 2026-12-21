import { useEffect, useState } from "react";
import { IClose } from "../icons";
import type { CompletedUpdateTask } from "./usePluginUpdates";
import { Button, IconButton } from "../components/ui";
import { GlassCard } from "../components/liquid-glass/glass-card";
import { FREETV_DIALOG_OPTICS, useGlassPreferences } from "../components/liquidGlassSupport";

export default function PluginUpdateToast({
  result,
  onInstall,
  onView,
}: {
  result: CompletedUpdateTask | null;
  onInstall: (ids: string[]) => void;
  onView: () => void;
}) {
  const { theme } = useGlassPreferences();
  const [dismissed, setDismissed] = useState<string>();
  const id = result?.id;
  useEffect(() => {
    if (!id) return;
    const timeout = window.setTimeout(() => setDismissed(id), 8000);
    return () => window.clearTimeout(timeout);
  }, [id]);

  const visible = result && dismissed !== id;
  if (!visible) return null;
  const availableIds = result.kind === "check" && result.availableIds?.length ? result.availableIds : null;
  const title = result.cancelled
    ? (result.kind === "check" ? "已取消更新检查" : "已取消插件更新")
    : result.isError
      ? (result.kind === "check" ? "检查更新失败" : "插件更新失败")
      : (result.kind === "check" ? "更新检查完成" : "插件更新完成");

  return <div className="hpp-import-notification">
    <GlassCard as="div" blur={10} tint={theme === "dark" ? 0.74 : 0.88} optics={FREETV_DIALOG_OPTICS} className="hpp-import-toast hpp-update-toast a-toast">
      <div role="status">
        <strong>{title}</strong>
        <p>{result.message}</p>
      </div>
      <div className="hpp-toast-actions">
        {availableIds && (
          <Button size="sm" className="hpp-import-toast-action" onClick={() => { onInstall(availableIds); setDismissed(result.id); }}>
            后台更新
          </Button>
        )}
        <Button size="sm" className="hpp-import-toast-action" onClick={() => { onView(); setDismissed(result.id); }}>
          查看
        </Button>
      </div>
      <IconButton size="sm" className="hpp-import-toast-close" aria-label="关闭更新通知" onClick={() => setDismissed(result.id)}><IClose size={16}/></IconButton>
    </GlassCard>
  </div>;
}
