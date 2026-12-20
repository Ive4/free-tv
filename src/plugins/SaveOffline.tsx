import { useCallback, useEffect, useRef, useState } from "react";
import { Button } from "../components/ui";
import { useStore } from "../store";
import {
  downloadPercent,
  formatDownloadBytes,
  formatDownloadSpeed,
  pluginCommand,
  pluginError,
  type DownloadItem,
  type PreparedMedia,
} from "./client";

export interface TrackSelection {
  subtitle: string | null;
  audio: string | null;
}

export interface MediaDownloadController {
  item: DownloadItem | null;
  busy: boolean;
  message: string;
  start: () => Promise<DownloadItem | null>;
  pause: () => Promise<void>;
  resume: () => Promise<void>;
}

export function useMediaDownload(
  media: PreparedMedia | null | undefined,
  title?: string,
  trackSelection?: TrackSelection,
  episodeLabel?: string,
): MediaDownloadController {
  const downloadable = !!media?.playback.downloadable;
  const sessionId = media?.sessionId;
  const version = media?.version;
  const [item, setItem] = useState<DownloadItem | null>(null);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const currentKey = useRef("");

  const key = downloadable && sessionId !== undefined && version !== undefined
    ? `${sessionId}:${version}`
    : "";

  const refreshStatus = useCallback(async () => {
    if (!downloadable || !sessionId || version === undefined) return;
    const expected = `${sessionId}:${version}`;
    try {
      const next = await pluginCommand<DownloadItem | null>("download.status", { sessionId, version });
      if (currentKey.current === expected) setItem(next);
    } catch {
      /* ignore transient poll failures while switching episodes */
    }
  }, [downloadable, sessionId, version]);

  useEffect(() => {
    currentKey.current = key;
    setItem(null);
    setMessage("");
    if (key) void refreshStatus();
  }, [key, refreshStatus]);

  useEffect(() => {
    if (!key || !item || (item.state !== "queued" && item.state !== "running")) return;
    const timer = window.setInterval(() => void refreshStatus(), 1000);
    return () => window.clearInterval(timer);
  }, [key, item?.state, refreshStatus]);

  const start = useCallback(async () => {
    if (!downloadable || !sessionId || version === undefined) return null;
    const expected = `${sessionId}:${version}`;
    setBusy(true);
    setMessage("");
    try {
      const added = await pluginCommand<DownloadItem>("download.add", {
        sessionId,
        version,
        title,
        trackSelection,
        episodeLabel,
      });
      if (currentKey.current === expected) {
        setItem(added);
        setMessage(
          added.state === "complete"
            ? "已保存，可在离线下载中观看。"
            : "已加入离线下载，当前播放将复用已下载内容。",
        );
      }
      return added;
    } catch (cause) {
      if (currentKey.current === expected) setMessage(pluginError(cause));
      return null;
    } finally {
      setBusy(false);
    }
  }, [downloadable, sessionId, version, title, trackSelection, episodeLabel]);

  const pause = useCallback(async () => {
    if (!item) return;
    setBusy(true);
    try {
      const updated = await pluginCommand<DownloadItem>("download.pause", { id: item.id });
      setItem(updated);
    } catch (cause) {
      setMessage(pluginError(cause));
    } finally {
      setBusy(false);
    }
  }, [item]);

  const resume = useCallback(async () => {
    if (!item) return;
    setBusy(true);
    try {
      const updated = await pluginCommand<DownloadItem>("download.resume", { id: item.id });
      setItem(updated);
    } catch (cause) {
      setMessage(pluginError(cause));
    } finally {
      setBusy(false);
    }
  }, [item]);

  return { item, busy, message, start, pause, resume };
}

export default function SaveOffline({
  media,
  title,
  trackSelection,
  episodeLabel,
  controller,
}: {
  media: PreparedMedia;
  title?: string;
  trackSelection?: TrackSelection;
  episodeLabel?: string;
  controller?: MediaDownloadController;
}) {
  const app = useStore();
  const fallback = useMediaDownload(controller ? null : media, title, trackSelection, episodeLabel);
  const state = controller ?? fallback;
  const { item, busy, message } = state;
  const pct = item ? downloadPercent(item) : null;
  const active = item && (item.state === "queued" || item.state === "running");
  const speed = item ? formatDownloadSpeed(item.speedBytesPerSec) : "";
  const segLabel = item?.totalSegments
    ? `${item.completedSegments ?? 0}/${item.totalSegments} 分片`
    : null;

  return <div className="save-offline-panel">
    <div className="save-offline-row">
      {!item || item.state === "complete" ? (
        <Button size="sm" disabled={busy || item?.state === "complete"} onClick={() => void state.start()}>
          {item?.state === "complete" ? "已离线保存" : "离线下载"}
        </Button>
      ) : (
        <>
          <Button size="sm" disabled={busy} onClick={() => void state.start()}>离线下载</Button>
          {active && <Button size="sm" disabled={busy} onClick={() => void state.pause()}>暂停</Button>}
          {(item.state === "paused" || item.state === "failed") &&
            <Button size="sm" disabled={busy} onClick={() => void state.resume()}>继续</Button>}
        </>
      )}
      {item && <Button size="sm" onClick={() => app.push({ kind: "downloads" })}>下载列表</Button>}
    </div>
    {item && item.state !== "complete" && (
      <>
        {pct !== null && (
          <progress className="downloads-progress" aria-label="当前视频下载进度" max={100} value={pct}/>
        )}
        <span className="save-offline-meta">
          {[
            item.state === "queued" ? "等待下载"
              : item.state === "running" ? "正在下载"
              : item.state === "paused" ? "已暂停"
              : "下载失败",
            pct !== null ? `${pct}%` : undefined,
            segLabel ?? `${formatDownloadBytes(item.bytes)}${item.totalBytes ? " / " + formatDownloadBytes(item.totalBytes) : ""}`,
            speed || undefined,
          ].filter(Boolean).join(" · ")}
        </span>
      </>
    )}
    {message && <p role="status" className="save-offline-meta m-0">{message}</p>}
  </div>;
}
