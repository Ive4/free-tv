import { useCallback, useEffect, useRef, useState } from "react";
import { BrowseFrame, Notice } from "./BrowsePages";
import { pluginCommand, pluginError, releaseMedia, type PreparedMedia } from "./client";
import PluginPlayer from "./PluginPlayer";
import { usePluginRequests } from "./usePluginRequests";

interface DownloadItem {
  id: string;
  title: string;
  state: "queued" | "running" | "paused" | "failed" | "complete";
  bytes: number;
  totalBytes: number | null;
  error: string | null;
}
const labels = {
  queued: "等待下载",
  running: "正在下载",
  paused: "已暂停",
  failed: "下载失败",
  complete: "已完成",
};

function formatSize(bytes: number) {
  return bytes >= 1024 * 1024 ? (bytes / (1024 * 1024)).toFixed(1) + " MB" : Math.round(bytes / 1024) + " KB";
}

export function SaveOffline({ media, title }: { media: PreparedMedia; title?: string }) {
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  async function save() {
    setBusy(true);
    setMessage("");
    try {
      const item = await pluginCommand<DownloadItem>("download.add", { sessionId: media.sessionId, version: media.version, title });
      setMessage(item.state === "complete" ? "已保存，可在离线下载中观看。" : "已加入离线下载。");
    } catch (cause) {
      setMessage(pluginError(cause));
    } finally {
      setBusy(false);
    }
  }
  return <div>
    <button disabled={busy} onClick={() => void save()}>保存离线</button>
    {message && <p role="status">{message}</p>}
  </div>;
}

export default function DownloadsPage({ active, onBack }: { active: boolean; onBack: () => void }) {
  const request = usePluginRequests();
  const [items, setItems] = useState<DownloadItem[]>([]);
  const [error, setError] = useState("");
  const [working, setWorking] = useState("");
  const [playing, setPlaying] = useState<{ media: PreparedMedia; position: number }>();
  const current = useRef<PreparedMedia | null>(null);
  const lastSave = useRef(0);
  const latestList = useRef(0);
  const reload = useCallback(async () => {
    const epoch = ++latestList.current;
    try {
      const list = await request<DownloadItem[]>("download.list");
      if (epoch === latestList.current) setItems(list);
    } catch (cause) {
      if (epoch === latestList.current && (cause as { code?: string })?.code !== "CANCELLED") setError(pluginError(cause));
    }
  }, [request]);

  useEffect(() => {
    if (!active) return;
    void reload();
    const timer = window.setInterval(() => void reload(), 700);
    return () => { window.clearInterval(timer); latestList.current++; };
  }, [active, reload]);

  useEffect(() => () => { if (current.current) releaseMedia(current.current.sessionId); }, []);

  async function operate(action: "pause" | "resume" | "remove" | "open", item: DownloadItem) {
    if (action === "remove" && !window.confirm("删除这项离线下载？")) return;
    setWorking(item.id);
    setError("");
    try {
      if (action === "open") {
        const media = await request<PreparedMedia>("download.open", { id: item.id });
        if (current.current) releaseMedia(current.current.sessionId);
        current.current = media;
        const saved = Number(localStorage.getItem("freetv.media.progress.download:" + item.id));
        lastSave.current = 0;
        setPlaying({ media, position: Number.isFinite(saved) && saved > 0 ? saved : 0 });
      } else {
        await request("download." + action, { id: item.id });
        await reload();
      }
    } catch (cause) {
      setError(pluginError(cause));
    } finally {
      setWorking("");
    }
  }

  return <BrowseFrame title="离线下载" tools={<button onClick={onBack}>返回</button>}>
    <Notice error={error}/>
    {playing && <section aria-label="离线播放器" className="hpp-player-box legacy-inline-player">
      <PluginPlayer key={playing.media.sessionId} media={playing.media} active={active} preparing={false} autoPlay
        position={playing.position} title={playing.media.playback.local?.title}
        onPosition={position => {
          const id = playing.media.playback.local?.id;
          if (id && performance.now() - lastSave.current >= 2000) {
            localStorage.setItem("freetv.media.progress." + id, String(position));
            lastSave.current = performance.now();
          }
        }}
        onFailure={() => setError("离线文件无法播放。")}
      />
    </section>}
    {!items.length && <p>还没有离线下载。</p>}
    <ul className="hpp-local-library">
      {items.map(item => <li key={item.id} className="hpp-local-entry">
        <h3>{item.title}</h3>
        <p>{labels[item.state]} · {formatSize(item.bytes)}{item.totalBytes ? " / " + formatSize(item.totalBytes) : ""}</p>
        {item.totalBytes && item.state !== "complete" && <progress aria-label={item.title + " 下载进度"} max={item.totalBytes} value={item.bytes}/>}
        {item.error && <p role="alert">{item.error}</p>}
        <div className="hpp-header-tools">
          {(item.state === "running" || item.state === "queued") &&
            <button disabled={!!working} onClick={() => void operate("pause", item)}>暂停下载</button>}
          {(item.state === "paused" || item.state === "failed") &&
            <button disabled={!!working} onClick={() => void operate("resume", item)}>继续下载</button>}
          {item.state === "complete" &&
            <button disabled={!!working} onClick={() => void operate("open", item)}>离线观看</button>}
          <button disabled={!!working} onClick={() => void operate("remove", item)}>删除下载</button>
        </div>
      </li>)}
    </ul>
  </BrowseFrame>;
}
