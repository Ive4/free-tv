import { useCallback, useEffect, useRef, useState } from "react";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { Button, SegmentedControl } from "../components/ui";
import { BrowseFrame, Notice } from "./BrowsePages";
import {
  downloadPercent,
  formatDownloadBytes,
  formatDownloadSpeed,
  pluginError,
  releaseMedia,
  type DownloadItem,
  type PreparedMedia,
} from "./client";
import PluginPlayer from "./PluginPlayer";
import { usePluginRequests } from "./usePluginRequests";
import { IDownload, IPauseF, IPlayF, ITrash } from "../icons";
import "./downloads-page.css";

type FilterKind = "all" | "active" | "complete";

const labels: Record<DownloadItem["state"], string> = {
  queued: "等待下载",
  running: "正在下载",
  paused: "已暂停",
  failed: "下载失败",
  complete: "已完成",
};

function formatBadge(format: string) {
  if (!format) return "解析中";
  if (format === "progressive") return "MP4";
  return format.toUpperCase();
}

export default function DownloadsPage({ active, onBack }: { active: boolean; onBack: () => void }) {
  const request = usePluginRequests();
  const [items, setItems] = useState<DownloadItem[]>([]);
  const [filter, setFilter] = useState<FilterKind>("all");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [working, setWorking] = useState("");
  const [playing, setPlaying] = useState<{
    downloadId: string;
    media: PreparedMedia;
    position: number;
    streaming: boolean;
  }>();
  const current = useRef<PreparedMedia | null>(null);
  const lastSave = useRef(0);
  const latestList = useRef(0);
  const canExportNative = isTauri();

  const reload = useCallback(async () => {
    const epoch = ++latestList.current;
    try {
      const list = await request<DownloadItem[]>("download.list");
      if (epoch === latestList.current) setItems(list);
    } catch (cause) {
      if (epoch === latestList.current && (cause as { code?: string })?.code !== "CANCELLED") {
        setError(pluginError(cause));
      }
    }
  }, [request]);

  useEffect(() => {
    if (!active) return;
    void reload();
    const timer = window.setInterval(() => void reload(), 700);
    return () => {
      window.clearInterval(timer);
      latestList.current++;
    };
  }, [active, reload]);

  useEffect(() => () => {
    if (current.current) releaseMedia(current.current.sessionId);
  }, []);

  const stopPlaying = useCallback(() => {
    if (current.current) {
      releaseMedia(current.current.sessionId);
      current.current = null;
    }
    setPlaying(undefined);
  }, []);

  async function operate(
    action: "pause" | "resume" | "remove" | "open" | "stream" | "export",
    item: DownloadItem,
  ) {
    if (action === "remove" && !window.confirm("删除这项离线下载？")) return;
    setWorking(item.id);
    setError("");
    setNotice("");
    try {
      if (action === "open" || action === "stream") {
        const media = await request<PreparedMedia>("download.open", {
          id: item.id,
          stream: action === "stream",
        });
        if (current.current) releaseMedia(current.current.sessionId);
        current.current = media;
        const saved = Number(
          localStorage.getItem("freetv.media.progress." + media.playback.local!.id)
          ?? localStorage.getItem("freetv.media.progress.download:" + item.id),
        );
        lastSave.current = 0;
        setPlaying({
          downloadId: item.id,
          media,
          position: Number.isFinite(saved) && saved > 0 ? saved : 0,
          streaming: action === "stream" && item.state !== "complete",
        });
        if (action === "stream") void reload();
      } else if (action === "export") {
        const exported = await invoke<boolean>("export_downloaded_video", { id: item.id });
        if (exported) setNotice(`已导出「${item.title}」到本地文件。`);
      } else {
        if (action === "remove" && playing?.downloadId === item.id) {
          stopPlaying();
        }
        await request("download." + action, { id: item.id });
        await reload();
      }
    } catch (cause) {
      setError(pluginError(cause));
    } finally {
      setWorking("");
    }
  }

  async function operateAll(action: "pause_all" | "resume_all") {
    setWorking(action);
    setError("");
    setNotice("");
    try {
      await request("download." + action);
      await reload();
    } catch (cause) {
      setError(pluginError(cause));
    } finally {
      setWorking("");
    }
  }

  const activeCount = items.filter(item => item.state === "running" || item.state === "queued").length;
  const pausedCount = items.filter(item => item.state === "paused").length;
  const completeCount = items.filter(item => item.state === "complete").length;
  const usedBytes = items.reduce((sum, item) => sum + (item.bytes || 0), 0);
  const visible = items.filter(item => {
    if (filter === "complete") return item.state === "complete";
    if (filter === "active") return item.state !== "complete";
    return true;
  });

  const playingItem = playing ? items.find(item => item.id === playing.downloadId) : undefined;
  const playingPercent = playingItem ? downloadPercent(playingItem) : null;
  const playingSpeed = playingItem ? formatDownloadSpeed(playingItem.speedBytesPerSec) : "";

  return <BrowseFrame title="离线下载" tools={<Button size="sm" onClick={onBack}>返回</Button>}>
    <div className="hpp-downloads-page">
      {!!items.length && (
        <div className="downloads-toolbar">
          <div className="downloads-summary">
            <SegmentedControl
              label="筛选下载任务"
              value={filter}
              onChange={value => setFilter(value as FilterKind)}
              options={[
                { value: "all", label: `全部 (${items.length})` },
                { value: "active", label: `未完成 (${items.length - completeCount})` },
                { value: "complete", label: `已完成 (${completeCount})` },
              ]}
            />
            <span>{formatDownloadBytes(usedBytes)}</span>
          </div>
          <div className="downloads-actions">
            {activeCount > 0 && (
              <Button size="sm" disabled={!!working} onClick={() => void operateAll("pause_all")}>
                <IPauseF size={14}/>全部暂停
              </Button>
            )}
            {pausedCount > 0 && (
              <Button size="sm" disabled={!!working} onClick={() => void operateAll("resume_all")}>
                <IPlayF size={14}/>全部继续
              </Button>
            )}
          </div>
        </div>
      )}
      <Notice error={error}/>
      {notice && <p className="downloads-notice" role="status">{notice}</p>}
      {playing && (
        <section aria-label="离线播放器" className="downloads-player-card">
          <div className="downloads-player-bar">
            <div className="downloads-player-status">
              <span>
                {playingItem?.state === "complete"
                  ? "已完成 · 离线观看"
                  : [
                      "边下边播",
                      playingPercent !== null ? `${playingPercent}%` : undefined,
                      playingSpeed || undefined,
                    ].filter(Boolean).join(" · ")}
              </span>
            </div>
            <Button size="sm" onClick={stopPlaying}>关闭播放器</Button>
          </div>
          <div className="hpp-player-box legacy-inline-player">
            <PluginPlayer
              key={playing.media.sessionId}
              media={playing.media}
              active={active}
              preparing={false}
              autoPlay
              position={playing.position}
              title={playing.media.playback.local?.title}
              onPosition={position => {
                const id = playing.media.playback.local?.id;
                if (id && performance.now() - lastSave.current >= 2000) {
                  localStorage.setItem("freetv.media.progress." + id, String(position));
                  lastSave.current = performance.now();
                }
              }}
              onFailure={() => setError(playing.streaming ? "边下边播暂时中断，请重试或检查网络。" : "离线文件无法播放。")}
            />
          </div>
        </section>
      )}
      {!items.length && (
        <div className="downloads-empty">
          <IDownload size={32}/>
          <p>还没有离线下载。</p>
        </div>
      )}
      {!!visible.length && (
        <ul className="downloads-list">
          {visible.map(item => {
            const pct = downloadPercent(item);
            const speed = item.state === "running" ? formatDownloadSpeed(item.speedBytesPerSec) : "";
            const isSegment = (item.format === "hls" || item.format === "dash") && !!item.totalSegments;
            const progressMax = isSegment ? item.totalSegments! : (item.totalBytes ?? 0);
            const progressValue = isSegment ? (item.completedSegments ?? 0) : item.bytes;
            const isActiveStream = playing?.downloadId === item.id && item.state !== "complete";
            const sizeText = isSegment
              ? `${item.completedSegments ?? 0}/${item.totalSegments} 分片 · ${formatDownloadBytes(item.bytes)}`
              : `${formatDownloadBytes(item.bytes)}${item.totalBytes ? " / " + formatDownloadBytes(item.totalBytes) : ""}`;
            return (
              <li key={item.id} className="downloads-card">
                <div className="downloads-card-head">
                  <div className="downloads-card-title">
                    <h3 title={item.title}>
                      {item.title}{item.episodeLabel ? ` · ${item.episodeLabel}` : ""}
                    </h3>
                  </div>
                  <div className="downloads-badges">
                    {(item.streaming || isActiveStream) && item.state !== "complete" && (
                      <span className="downloads-pill is-streaming">边下边播</span>
                    )}
                    <span className={`downloads-pill${item.state === "complete" ? " is-complete" : ""}`}>
                      {formatBadge(item.format)}
                    </span>
                  </div>
                </div>
                <p className="downloads-meta">
                  {[
                    labels[item.state],
                    pct !== null && item.state !== "complete" ? `${pct}%` : undefined,
                    sizeText,
                    speed || undefined,
                  ].filter(Boolean).join(" · ")}
                </p>
                {progressMax > 0 && item.state !== "complete" && (
                  <progress
                    className="downloads-progress"
                    aria-label={item.title + " 下载进度"}
                    max={progressMax}
                    value={Math.min(progressValue, progressMax)}
                  />
                )}
                {item.error && <p className="downloads-error" role="alert">{item.error}</p>}
                <div className="downloads-card-actions">
                  {item.state !== "complete" && item.canStream && (
                    <Button size="sm" variant="primary" disabled={!!working} onClick={() => void operate("stream", item)}>
                      边下边播
                    </Button>
                  )}
                  {(item.state === "running" || item.state === "queued") && (
                    <Button size="sm" disabled={!!working} onClick={() => void operate("pause", item)}>暂停</Button>
                  )}
                  {(item.state === "paused" || item.state === "failed") && (
                    <Button size="sm" disabled={!!working} onClick={() => void operate("resume", item)}>继续</Button>
                  )}
                  {item.state === "complete" && (
                    <Button size="sm" variant="primary" disabled={!!working} onClick={() => void operate("open", item)}>播放</Button>
                  )}
                  {item.state === "complete" && canExportNative && item.canExport && (
                    <Button size="sm" disabled={!!working} onClick={() => void operate("export", item)}>导出视频</Button>
                  )}
                  <Button size="sm" disabled={!!working} onClick={() => void operate("remove", item)}>
                    <ITrash size={14}/>删除
                  </Button>
                </div>
              </li>
            );
          })}
        </ul>
      )}
    </div>
  </BrowseFrame>;
}
