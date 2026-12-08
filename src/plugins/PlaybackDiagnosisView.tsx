import { useState } from "react";
import { pluginCommand, type PlaybackDiagnosis } from "./client";

const stages = { plugin: "插件", resolve: "解析", media: "媒体读取", player: "播放器" };
const statuses = { passed: "通过", failed: "失败", notRun: "未执行" };

export function PlaybackDiagnosisView({ diagnosis, requestId, session }: {
  diagnosis?: PlaybackDiagnosis;
  requestId?: string;
  session?: { sessionId: string; version: number };
}) {
  const [visible, setVisible] = useState(false);
  const [lookup, setLookup] = useState<PlaybackDiagnosis | null>();
  const report = diagnosis ?? lookup;
  const toggle = async () => {
    setVisible(!visible);
    if (visible || diagnosis) return;
    const result = await (requestId
      ? pluginCommand<PlaybackDiagnosis | null>("media.diagnosis", { requestId })
      : pluginCommand<PlaybackDiagnosis | null>("media.diagnosis.current", session))
      .catch(() => null);
    setLookup(result);
  };
  return <div className="hpp-diagnosis">
    <button type="button" aria-expanded={visible} onClick={() => void toggle()}>{visible ? "收起诊断" : "查看诊断"}</button>
    {visible && (report ? <ul className="source-check-evidence" aria-label="播放诊断">
      {report.steps.map(step => <li key={step.stage}>
        <strong>{stages[step.stage]} · {statuses[step.status]}</strong>
        {step.status !== "notRun" && <span>{step.message}</span>}
      </li>)}
    </ul> : <p role="status">{lookup === undefined ? "正在读取诊断…" : "暂无本次诊断记录"}</p>)}
  </div>;
}
