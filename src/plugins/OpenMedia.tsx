import { invoke } from "@tauri-apps/api/core";
import { useEffect, useId, useRef, useState } from "react";
import { Button } from "../components/ui";
import LoadingStatus from "../components/LoadingStatus";
import { GlassInput } from "../components/liquid-glass/glass-input";
import { BrowseFrame, Notice } from "./BrowsePages";
import { cancelTorrentSelection, pluginCommand, pluginError, releaseMedia, type PreparedMedia, type TorrentFileSelection } from "./client";
import PluginPlayer from "./PluginPlayer";
import TorrentFiles from "./TorrentFiles";
import SaveOffline from "./SaveOffline";

export default function OpenMedia({ active, onBack }: { active: boolean; onBack: () => void }) {
  const inputId = useId();
  const [address, setAddress] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [selection, setSelection] = useState<TorrentFileSelection | null>(null);
  const [playing, setPlaying] = useState<{ media: PreparedMedia; position: number } | null>(null);
  const request = useRef<string | null>(null);
  const current = useRef<PreparedMedia | null>(null);
  const lastSaved = useRef(0);

  const cancel = () => {
    if (request.current) cancelTorrentSelection(request.current);
    request.current = null;
  };

  useEffect(() => () => {
    cancel();
    if (current.current) releaseMedia(current.current.sessionId);
  }, []);

  const begin = async (read: (requestId: string) => Promise<PreparedMedia | null>, requestId: string = crypto.randomUUID()) => {
    if (request.current !== requestId) cancel();
    request.current = requestId;
    setBusy(true);
    setError("");
    setSelection(null);
    try {
      const media = await read(requestId);
      if (request.current !== requestId) {
        if (media) releaseMedia(media.sessionId);
        return;
      }
      if (!media) return;
      const key = progressKey(media);
      const saved = key ? Number(localStorage.getItem(key)) : 0;
      if (current.current) releaseMedia(current.current.sessionId);
      current.current = media;
      lastSaved.current = 0;
      setPlaying({ media, position: Number.isFinite(saved) && saved > 0 ? saved : 0 });
    } catch (failure) {
      const files = (failure as { playbackChoices?: { torrentFiles?: TorrentFileSelection } } | null)?.playbackChoices?.torrentFiles;
      if (request.current !== requestId) {
        if (files) cancelTorrentSelection(files.requestId);
        return;
      }
      if (files) setSelection(files);
      else setError(pluginError(failure));
    } finally {
      if (request.current === requestId) setBusy(false);
    }
  };

  return <BrowseFrame title="打开媒体" tools={<Button size="sm" onClick={onBack}>返回</Button>}>
    <form className="hpp-playback-options" onSubmit={event => {
      event.preventDefault();
      if (address.trim()) void begin(requestId => pluginCommand("media.open_input", { url: address, requestId }));
    }}>
      <label htmlFor={inputId}>媒体地址</label>
      <GlassInput id={inputId} className="w-full max-w-[560px]" value={address} onValueChange={setAddress} onClear={() => setAddress("")} placeholder="磁力、MP4、HLS 或 DASH 地址" />
      <Button variant="primary" size="sm" type="submit" disabled={busy || !address.trim()}>播放</Button>
      <Button size="sm" disabled={busy} onClick={() => void begin(requestId => invoke("media_open_file", { requestId }))}>选择本地文件</Button>
      {busy && <Button size="sm" onClick={() => { cancel(); setBusy(false); }}>取消</Button>}
    </form>
    {busy && <LoadingStatus>正在准备媒体…</LoadingStatus>}
    <Notice error={error}/>
    {selection && <TorrentFiles files={selection.files} busy={busy} onChoose={fileIndex => {
      void begin(requestId => pluginCommand("media.torrent.select", { requestId, fileIndex }), selection.requestId);
    }} onCancel={() => { cancel(); setSelection(null); }}/>}
    {playing?.media.playback.downloadable && <SaveOffline key={playing.media.sessionId} media={playing.media}/>}
    {playing && <section className="hpp-player-box legacy-inline-player" aria-label="媒体播放器">
      <PluginPlayer key={playing.media.sessionId} media={playing.media} active={active} preparing={false} autoPlay
        position={playing.position}
        onPosition={position => {
          if (current.current !== playing.media || performance.now() - lastSaved.current < 2000) return;
          const key = progressKey(playing.media);
          if (key) {
            localStorage.setItem(key, String(position));
            lastSaved.current = performance.now();
          }
        }}
        onFailure={() => setError("播放已中断，可以重新打开当前媒体。")}
      />
    </section>}
  </BrowseFrame>;
}

function progressKey(media: PreparedMedia) {
  return media.playback.local && `freetv.media.progress.${media.playback.local.id}`;
}
