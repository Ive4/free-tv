import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Button } from "../components/ui";
import { InlineLoading } from "../components/LoadingStatus";
import { pluginCommand, pluginError, type PlaybackDiagnosis } from "./client";

const stages = { plugin: "插件", resolve: "解析", media: "媒体读取", player: "播放器" };
const statuses = { passed: "通过", failed: "失败", notRun: "未执行" };

export function PlaybackDiagnosisView({ diagnosis, requestId, session }: {
  diagnosis?: PlaybackDiagnosis;
  requestId?: string;
  session?: { sessionId: string; version: number };
}) {
  const [visible, setVisible] = useState(false);
  const [lookup, setLookup] = useState<PlaybackDiagnosis | null>();
  const [saving, setSaving] = useState(false);
  const [feedback, setFeedback] = useState("");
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
  const save = async () => {
    if (!report) return;
    setSaving(true);
    setFeedback("");
    try {
      const saved = await invoke<boolean>("export_playback_diagnostics", { requestId: report.requestId });
      if (saved) setFeedback("诊断文件已保存");
    } catch (error) {
      setFeedback(pluginError(error));
    } finally {
      setSaving(false);
    }
  };
  return <div className="hpp-diagnosis">
    <Button size="sm" aria-expanded={visible} onClick={() => void toggle()}>{visible ? "收起诊断" : "查看诊断"}</Button>
    {visible && (report ? <><ul className="source-check-evidence" aria-label="播放诊断">
      {report.steps.map(step => <li key={step.stage}>
        <strong>{stages[step.stage]} · {statuses[step.status]}</strong>
        {step.status !== "notRun" && <span>{step.message}</span>}
      </li>)}
    </ul><Button size="sm" loading={saving} onClick={() => void save()}>导出诊断</Button>
    {feedback && <p role="status">{feedback}</p>}</> : lookup === undefined ? <InlineLoading>正在读取诊断…</InlineLoading> : <p role="status">暂无本次诊断记录</p>)}
  </div>;
}
