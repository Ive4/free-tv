import { useState } from "react";
import { Button } from "../components/ui";
import { pluginCommand, pluginError, type PreparedMedia } from "./client";

export default function SaveOffline({ media, title, trackSelection }: {
  media: PreparedMedia;
  title?: string;
  trackSelection?: { subtitle: string | null; audio: string | null };
}) {
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  async function save() {
    setBusy(true);
    setMessage("");
    try {
      const item = await pluginCommand<{ state: string }>("download.add", {
        sessionId: media.sessionId, version: media.version, title, trackSelection,
      });
      setMessage(item.state === "complete" ? "已保存，可在离线下载中观看。" : "已加入离线下载。");
    } catch (cause) {
      setMessage(pluginError(cause));
    } finally {
      setBusy(false);
    }
  }
  return <div>
    <Button size="sm" disabled={busy} onClick={() => void save()}>离线下载</Button>
    {message && <p role="status">{message}</p>}
  </div>;
}
