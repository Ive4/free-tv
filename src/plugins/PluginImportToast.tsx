import { useEffect, useState } from "react";
import { IClose } from "../icons";
import type { ImportResult } from "./usePluginImport";

export default function PluginImportToast({ result, onView }: { result: ImportResult | null; onView: (id: string) => void }) {
  const [dismissed, setDismissed] = useState<string>();
  const id = result?.id;
  useEffect(() => {
    if (!id) return;
    const timeout = window.setTimeout(() => setDismissed(id), 8000);
    return () => window.clearTimeout(timeout);
  }, [id]);

  const visible = result && dismissed !== id;
  return <div className="hpp-import-notification">
    <div className={visible ? "hpp-import-toast a-toast" : undefined}>
      <div role="status">
        {visible && (result.stage === "failed" ? <>
          <strong>插件导入失败</strong>
          <p>{result.message}</p>
        </> : <>
          <strong>{result.retryError ? "插件重试失败" : "插件导入完成"}</strong>
          <p>{result.retryError || <>成功 {result.succeeded} 项 · 失败 {result.failed} 项{result.cancelled > 0 && ` · 已取消 ${result.cancelled} 项`}</>}</p>
        </>)}
      </div>
      {visible && <>
        <button type="button" className="hpp-import-toast-action" onClick={() => { onView(result.id); setDismissed(result.id); }}>
          {result.stage === "complete" && result.retry ? "查看并重试" : "查看结果"}
        </button>
        <button type="button" className="hpp-import-toast-close" aria-label="关闭导入通知" onClick={() => setDismissed(result.id)}><IClose size={16}/></button>
      </>}
    </div>
  </div>;
}
