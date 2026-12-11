import { Button } from "../components/ui";
import LoadingStatus from "../components/LoadingStatus";
import type { PluginListState } from "./HostContext";

export default function PluginListFeedback({ state, retry, media = false }: {
  state: Exclude<PluginListState, { kind: "ready" }>;
  retry: () => Promise<void>;
  media?: boolean;
}) {
  if (state.kind === "failed") return <>
    <p role="alert" className="hpp-error">插件列表加载失败 · {state.error}</p>
    <Button size="sm" onClick={() => void retry()}>重新加载插件</Button>
  </>;
  return <LoadingStatus media={media}>正在加载插件…</LoadingStatus>;
}
