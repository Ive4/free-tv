import { useEffect, useRef, useState, type ReactNode } from "react";
import { fmtTime } from "../format";
import { playbackRates } from "../playbackRates";
import { registerBackHandler } from "../back";
import { useSeekInput } from "../useSeekInput";
import type { PreparedMedia } from "../plugins/client";
import SeekPreview from "./SeekPreview";
import { IHeart, IHeartF, IDownload, IList, IMore, ICheck, ICompress, IExpand, ILockF, ISkipBack, ISkipForward, IPauseF, IPlayF, IVol, IVolMute } from "../icons";
import { RangeSlider } from "./liquid-glass/controls/RangeSlider";
import { GlassMenu, GlassMenuContent, GlassMenuLabel, GlassMenuRadioGroup, GlassMenuRadioItem, GlassMenuTrigger } from "./liquid-glass/glass-menu";

type PlaybackButtonsProps = {
  isTv: boolean;
  paused: boolean;
  onToggle: () => void;
  onPrevious?: () => void;
  onNext?: () => void;
  onEpisodes?: () => void;
  handoff?: ReactNode;
};

export function PlaybackButtons({ isTv, paused, onToggle, onPrevious, onNext, onEpisodes, handoff }: PlaybackButtonsProps) {
  const showEpisodeNavigation = !!(onEpisodes || onPrevious || onNext);
  const playLabel = paused ? "播放" : "暂停";

  return (
    <div className="player-transport" role="group" aria-label="播放控制">
      {showEpisodeNavigation && (
        <button type="button" className="player-control" aria-label="上一集"
          title="上一集" aria-keyshortcuts={isTv ? undefined : "PageUp"} disabled={!onPrevious} onClick={onPrevious}>
          <ISkipBack size={18} strokeWidth={1.7}/>
        </button>
      )}
      <button type="button" className="player-control primary-play" data-tv-initial={isTv || undefined}
        aria-label={playLabel} title={playLabel} aria-keyshortcuts={isTv ? undefined : "Space"} onClick={onToggle}>
        {paused ? <IPlayF size={22}/> : <IPauseF size={22}/>}
      </button>
      {showEpisodeNavigation && (
        <button type="button" className="player-control" aria-label="下一集"
          title="下一集" aria-keyshortcuts={isTv ? undefined : "PageDown"} disabled={!onNext} onClick={onNext}>
          <ISkipForward size={18} strokeWidth={1.7}/>
        </button>
      )}
      {handoff}
      {onEpisodes && (
        <button type="button" className="player-control player-episode-list" aria-label="选集"
          title="选集" aria-keyshortcuts={isTv ? undefined : "E"} onClick={onEpisodes}>
          <IList size={19}/>
        </button>
      )}
    </div>
  );
}

type Props = PlaybackButtonsProps & {
  favorite?: boolean; onFavorite?: () => void;
  download?: { state?: "queued" | "running" | "paused" | "failed" | "complete"; percent?: number | null; busy?: boolean; onClick: () => void };
  acceleration?: ReactNode;
  mobile?: boolean; onMore?: () => void;
  time: number;
  duration: number;
  buffered?: number;
  rate: number;
  muted: boolean;
  volume: number;
  fullscreen?: boolean;
  visible?: boolean;
  seekEnabled?: boolean;
  seekKey?: string;
  seekPreviewMedia?: Pick<PreparedMedia, "url" | "format">;
  seekPreviewReady: boolean;
  onSeek: (t: number, source?: string) => void;
  onSeekInteraction?: (phase: string, input: string, target: number, pointerTarget?: number) => void;
  onRate: (r: number) => void;
  onMute: () => void;
  onVolume: (v: number) => void;
  onLock: () => void;
  onFullscreen: () => void;
};

const clock = (s: number) => fmtTime(Math.max(0, s || 0)).padStart(5, "0");

export default function PlayerControls({
  isTv,
  favorite=false, onFavorite, download, acceleration, mobile=false, onEpisodes, onMore, paused, time, duration, buffered = 0, rate, muted, volume, fullscreen = false,
  visible = true, seekEnabled = true, seekKey, seekPreviewMedia, seekPreviewReady, onToggle, onSeek, onSeekInteraction, onRate, onMute, onVolume, onLock, onFullscreen, onNext, onPrevious, handoff,
}: Props) {
  const [speedOpen, setSpeedOpen] = useState(false);
  const boxRef = useRef<HTMLDivElement>(null);
  const seek = useSeekInput({ time, duration, enabled: seekEnabled, resetKey: seekKey, hoverEnabled: !!seekPreviewMedia, onInteraction: onSeekInteraction,
    onSeek: (target, input) => onSeek(target, `desktop_${input}`) });
  const pct = duration ? Math.min(100, (seek.time / duration) * 100) : 0;

  useEffect(() => {
    if (!speedOpen || !isTv) return;
    const unregister = registerBackHandler(() => { setSpeedOpen(false); return true; }, 20);
    const outside = (e: PointerEvent) => { if (!boxRef.current?.contains(e.target as Node)) setSpeedOpen(false); };
    document.addEventListener("pointerdown", outside);
    return () => { unregister(); document.removeEventListener("pointerdown", outside); };
  }, [speedOpen, isTv]);

  return (
    <div ref={boxRef} className={`desktop-controls ${mobile?"hg-mobile-controls":""} ${fullscreen ? "is-fullscreen" : ""} ${visible ? "" : "is-hidden"}`}
      onPointerDown={(e) => e.stopPropagation()}>
      <div className="hg-player-times"><span>{clock(seek.time)}</span><span>{clock(duration)}</span></div>
      <div className={`desktop-seek ${seekEnabled ? "is-seekable" : ""} ${seek.scrubbing ? "is-scrubbing" : ""}`}>
        <div className="desktop-seek-track">
          <span className="desktop-seek-buffer" style={{ width: `${Math.min(1, buffered) * 100}%` }} />
          <span className="desktop-seek-played" style={{ width: `${pct}%` }} />
        </div>
        <span className="desktop-seek-thumb" aria-hidden="true" style={{ left: `${pct}%` }} />
        <input aria-label="播放进度" type="range" data-tv-step={isTv ? 5 : undefined} {...seek.inputProps} />
        {seekPreviewMedia && seek.hoverTime !== null && (
          <SeekPreview key={seekKey} media={seekPreviewMedia} ready={seekPreviewReady} time={seek.hoverTime} duration={duration} label={clock(seek.hoverTime)} />
        )}
      </div>

      <div className="desktop-control-row">
        <PlaybackButtons isTv={isTv} paused={paused} onToggle={onToggle} onPrevious={onPrevious} onNext={onNext} onEpisodes={onEpisodes} handoff={handoff}/>
        <div className="player-options">
          {!mobile && <>
            <div className="player-volume">
              <button className="player-control" aria-label={muted ? "开启声音" : "静音"} title="静音 M" onClick={onMute}>
                {muted || volume === 0 ? <IVolMute size={20} strokeWidth={1.6} /> : <IVol size={20} strokeWidth={1.6} />}
              </button>
              <div className="player-volume-slider">
                <RangeSlider
                  theme="dark"
                  size="sm"
                  label=""
                  ariaLabel="音量"
                  showValue={false}
                  min={0}
                  max={100}
                  step={1}
                  value={muted ? 0 : Math.round(volume * 100)}
                  onChange={(v) => onVolume(v / 100)}
                  className="w-[74px]"
                />
              </div>
            </div>
            <div className="player-speed-slot">
              {isTv ? (
                <>
                  <button className={`player-control player-speed ${rate !== 1 ? "is-on" : ""}`} aria-label="倍速" aria-expanded={speedOpen}
                    title="播放速度" onClick={() => setSpeedOpen((v) => !v)}>
                    {Number.isInteger(rate) ? rate.toFixed(1) : rate}x
                  </button>
                  {isTv && speedOpen && (
                    <div className="player-speed-menu" role="menu" data-tv-modal>
                      <span className="player-menu-title">播放速度</span>
                      {playbackRates.map((v) => (
                        <button key={v} role="menuitemradio" aria-checked={rate === v} onClick={() => { onRate(v); setSpeedOpen(false); }}>
                          <span>{v === 1 ? "正常" : `${v}x`}</span>{rate === v && <ICheck size={14} />}
                        </button>
                      ))}
                    </div>
                  )}
                </>
              ) : (
                <GlassMenu open={speedOpen} onOpenChange={setSpeedOpen} opening="stretch">
                  <GlassMenuTrigger asChild>
                    <button
                      type="button"
                      aria-label="倍速"
                      title="播放速度"
                      className={`player-control player-speed ${rate !== 1 ? "is-on" : ""}`}
                    >
                      {Number.isInteger(rate) ? rate.toFixed(1) : rate}x
                    </button>
                  </GlassMenuTrigger>
                  <GlassMenuContent data-theme="dark" side="top" align="end" sideOffset={14} className="min-w-36">
                    <GlassMenuRadioGroup value={String(rate)} onValueChange={(v) => onRate(Number(v))}>
                      <GlassMenuLabel>播放速度</GlassMenuLabel>
                      {playbackRates.map((v) => (
                        <GlassMenuRadioItem key={v} value={String(v)} closeOnSelect>
                          {v === 1 ? "正常" : `${v}x`}
                        </GlassMenuRadioItem>
                      ))}
                    </GlassMenuRadioGroup>
                  </GlassMenuContent>
                </GlassMenu>
              )}
            </div>
          </>}
          {!isTv && <button className="player-control" aria-label="锁定播放控制" title="锁定播放控制" onClick={onLock}><ILockF size={18}/></button>}
          {!mobile && onFavorite && <button className={`player-control ${favorite ? "is-on" : ""}`} aria-label={favorite ? "取消本地收藏" : "本地收藏"} aria-pressed={favorite} title={favorite ? "取消收藏" : "收藏"} onClick={onFavorite}>{favorite ? <IHeartF size={20}/> : <IHeart size={20}/>}</button>}
          {!mobile && download && (
            <button
              type="button"
              disabled={download.busy}
              className={`player-control ${download.state === "complete" || download.state === "running" ? "is-on" : ""}`}
              aria-label={download.state === "complete" ? "已离线保存" : download.state === "running" || download.state === "queued" ? `正在下载${download.percent !== null && download.percent !== undefined ? ` ${download.percent}%` : ""}` : "下载视频"}
              title={download.state === "complete" ? "已离线保存" : "下载视频（边下边播）"}
              onClick={download.onClick}
            >
              {download.state === "complete" ? <ICheck size={18}/> : <IDownload size={19}/>}
              {(download.state === "running" || download.state === "queued") && download.percent !== null && download.percent !== undefined && (
                <span className="text-[11px] tabular-nums ml-1">{download.percent}%</span>
              )}
            </button>
          )}
          {!isTv && <button className="player-control" aria-label={fullscreen ? "退出全屏" : "全屏"} title={fullscreen ? "退出全屏" : "全屏"} onClick={onFullscreen}>
            {fullscreen ? <ICompress size={20} strokeWidth={1.6} /> : <IExpand size={20} strokeWidth={1.6} />}
          </button>}
          {!mobile && acceleration}
          {!mobile && <button className="player-control" aria-label="更多" title="更多" onClick={onMore}><IMore size={22}/></button>}
        </div>
      </div>
    </div>
  );
}
