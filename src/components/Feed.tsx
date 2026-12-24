import { usePlaybackHandoffControl } from "../remote/PlaybackHandoffControl";
import type { PlaybackHandoffTarget } from "../remote/playbackHandoff";
import React, { useCallback, useEffect, useId, useMemo, useRef, useState, type MouseEventHandler, type ReactNode } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { setMobileOrientation } from "../orientation";
import { isAndroidTv, isMobile, platform } from "../environment";
import { isTauri } from "@tauri-apps/api/core";
import { useHost } from "../plugins/HostContext";
import { fmtTime } from "../format";
import { playbackRates } from "../playbackRates";
import { useStore } from "../store";
import { PlaybackWindowActions } from "./DesktopChrome";
import { Button, GlassNativeSelect, Sheet } from "./ui";
import { GlassButton } from "./liquid-glass/glass-button";
import { RangeSlider } from "./liquid-glass/controls/RangeSlider";
import CoverImage from "./CoverImage";
import VideoSurface, { type VideoHandle, type InitialHandoff } from "./VideoSurface";
import { canRenderAss } from "../plugins/mediaCapabilities";
import type { ExternalAudioState } from "../plugins/externalAudio";
import PlayerControls, { PlaybackButtons } from "./PlayerControls";
import LoadingStatus from "./LoadingStatus";
import PlaybackLock from "./PlaybackLock";
import { registerBackHandler } from "../back";
import { registerRemotePlayback, type PlaybackHandler, type RemoteEpisode, type RemotePlayback } from "../remote/tvActions";
import { useVerticalSwipe } from './useVerticalSwipe';
import { downloadPercent, type PreparedMedia } from "../plugins/client";
import { PlaybackDiagnosisView } from "../plugins/PlaybackDiagnosisView";
import SaveOffline, { useMediaDownload } from "../plugins/SaveOffline";
import { PlayerProxyPanel, PlayerProxyQuickSelect } from "../plugins/PlayerProxyPanel";
import {
  MediaAccelerationButton,
  MediaAccelerationIconButton,
  MediaAccelerationPanel,
  useMediaAcceleration,
} from "../plugins/MediaAccelerationControl";
import { IMore, ICheck, IDownload, IHeart, IHeartF, IBack, IBoltF, IChevR, IChevronDown, IClose, ICommentF, ICompress, IExpand, ILink, IList, ILockF, IPauseF, IPlayF, ISettings, IVol, IVolMute } from "../icons";
import { FREETV_MEDIA_OPTICS, useGlassPreferences } from "./liquidGlassSupport";

export type PlayerPanel = "detail" | "episodes" | "comments" | "playback";
type SurfacePanel = PlayerPanel | "more" | "proxy" | "acceleration";
export interface FeedPresentation {
  playIntent?: number; mode?: "preview" | "feed" | "full"; onOpenDetail?: () => void;
  sourceName?: string; onBeginPlayback?: () => void; onChooseSource?: MouseEventHandler<HTMLButtonElement>;
  title?: string; author?: string; description?: string; score?: number; poster?: string; posterPending?: boolean;
  episodeLabel?: string; qualityLabel?: string; episodeCount?: number; favorite?: boolean; onFavorite?: () => void;
  panels?: Partial<Record<PlayerPanel, ReactNode>>; social?: ReactNode;
  onPanelChange?: (panel: PlayerPanel) => void;
  onRemoteSources?: () => void;
  onBack?: () => void; onNext?: () => void; onPrevious?: () => void; onNextEpisode?: () => void; onPreviousEpisode?: () => void;
  queueIndex?: number; total?: number;
  previousPreview?: { title: string; poster?: string; posterPending?: boolean }; nextPreview?: { title: string; poster?: string; posterPending?: boolean };
}
export interface FeedProps extends FeedPresentation {
  pluginId?: string;
  initialHandoff?: InitialHandoff;
  handoffEpisode?: { playbackId: string; target: Omit<PlaybackHandoffTarget, "positionSec"> };
  autoPlay?: boolean;
  media: PreparedMedia | null; position: number; active?: boolean; preparing?: boolean; error?: string; onRetry?: () => void;
  diagnosisId?: string;
  live?: boolean;
  onPosition: (t: number, duration?: number) => void; onFailure: () => void;
  onPlaying?: () => void; onStopped?: () => void; onEnded?: () => void;
  onBuffer?: (seconds: number) => void; onWaiting?: () => void;
  onRemoteAutoNext?: (enabled: boolean) => void;
  onRemoteLibrary?: (kind: "favorite" | "track") => Promise<string>;
  remoteEpisodes?: {
    currentIndex?: number;
    currentLabel: string;
    items: RemoteEpisode[];
    previous?: () => void;
    next?: () => void;
    select?: (index: number) => boolean;
    jump?: (episode: number, season?: number) => boolean;
    loadMore?: () => void;
  };
}

function PlaybackLoading({ buffering = false }: { buffering?: boolean }) {
  return <div className="absolute inset-0 z-10 flex items-center justify-center pointer-events-none">
    <LoadingStatus media>{buffering ? "正在缓冲…" : "准备播放…"}</LoadingStatus>
  </div>;
}

/** Restored from 5f88442 Feed: shared desktop chrome and mobile gestures.
 * Plugin adapters own metadata, sessions and persistence; this component owns presentation. */
export default function Feed({pluginId, media, position, initialHandoff, handoffEpisode, autoPlay=true, active=true, live=false, preparing=false, error="", diagnosisId, onRetry, onPosition, onFailure, onPlaying, onStopped, onEnded, onBuffer, onWaiting, remoteEpisodes, onRemoteAutoNext, onRemoteLibrary,
 title="", author="", sourceName, onBeginPlayback, onChooseSource, poster:posterUrl, posterPending=false, episodeLabel="", qualityLabel, episodeCount=0, favorite=false, onFavorite,
 playIntent=0, mode="full", onOpenDetail, panels={}, social, onPanelChange, onRemoteSources, onBack, onNext, onPrevious, onNextEpisode, onPreviousEpisode, queueIndex=0, total=1, previousPreview, nextPreview}: FeedProps) {
  const { prefs } = useHost();
  const { glassEnabled: _, motionOff } = useGlassPreferences();
  const store=useStore(), {muted,setMuted,volume,setVolume,isTv,desktopTvMode}=store;
  const activeRef = useRef(active); activeRef.current = active;
  const isDesktop=!isMobile, usesDesktopUi=isDesktop || isTv, preview=mode!=="full";
  const isTouch = isMobile && !isTv;
  const playerRootRef = useRef<HTMLDivElement>(null);
  const boxRef=useRef<HTMLDivElement>(null), videoRef=useRef<VideoHandle>(null);
  const handoff = usePlaybackHandoffControl(handoffEpisode ? {
    playbackId: handoffEpisode.playbackId,
    getTarget: () => ({ ...handoffEpisode.target, positionSec: videoRef.current?.el()?.currentTime ?? position }),
    pause: () => videoRef.current?.pause(),
  } : null);
  const lastWheel=useRef(0);
  const playKey=media ? `${media.sessionId}:${media.version}` : "pending", playUrl=media?.url;
  const [hint,setHint]=useState("");
  const toast=(message:string,_kind?:string)=>setHint(message);
  useEffect(()=>{if(!hint)return;const t=window.setTimeout(()=>setHint(""),2200);return()=>window.clearTimeout(t);},[hint]);
  const [subtitle,setSubtitle]=useState(-1);
  useEffect(()=>setSubtitle(media?.playback.subtitles?.filter(t=>t.format==="vtt" || t.format==="ass" && canRenderAss()).findIndex(t=>t.default)??-1),[playKey]);
  const [time, setTime] = useState(0);
  const [duration, setDuration] = useState(0);
  const [vsize, setVsize] = useState({ w: 0, h: 0 });
  const [buffered, setBuffered] = useState(0);
  const [playback, setPlayback] = useState<{ key: string; phase: 'loading' | 'playing' | 'paused'; hasPlayed: boolean }>({
    key: playKey, phase: 'loading', hasPlayed: false,
  });
  const phase = preparing || playback.key !== playKey ? 'loading' : playback.phase;
  const paused = phase === 'paused', waiting = phase === 'loading';
  const buffering = !preparing && playback.key === playKey && playback.hasPlayed;
  const setPhase = (phase: typeof playback.phase) => setPlayback(previous => ({
    key: playKey, phase, hasPlayed: phase === 'playing' || (previous.key === playKey && previous.hasPlayed),
  }));
  const [controlsLocked, setControlsLocked] = useState(false);
  const [rate, setRate] = useState(1);
  const [holdSpeed, setHoldSpeed] = useState(false);
  const [speedLock, setSpeedLock] = useState(false);
  const changeRate = (value: number) => {
    setHoldSpeed(false);
    setSpeedLock(false);
    setRate(value);
    videoRef.current?.rate(value);
  };
  const subtitles = media?.playback.subtitles?.filter(track => track.format === "vtt" || track.format === "ass" && canRenderAss());
  const chooseSubtitle = setSubtitle;
  const audioTracks = media?.playback.audioTracks;
  const [audioChoice, setAudioChoice] = useState<{ sessionId: string; id: string }>();
  const [audioLoadingUrl, setAudioLoadingUrl] = useState("");
  const savedAudioId = audioChoice?.sessionId === media?.sessionId ? audioChoice?.id : undefined;
  const audioTrack = savedAudioId === "" ? null : (
    audioTracks?.find(track => track.id === savedAudioId) ?? audioTracks?.find(track => track.default) ?? null
  );
  const chooseAudio = (id: string) => {
    if (media) setAudioChoice({ sessionId: media.sessionId, id });
  };
  const onAudioState = (state: ExternalAudioState) => {
    setAudioLoadingUrl(state === "loading" ? audioTrack?.url ?? "" : "");
    if (state === "error") {
      chooseAudio("");
      toast("独立音轨载入失败，已恢复视频原声");
    }
  };
  const [err, setErr] = useState("");
  const playbackDiagnosis = (diagnosisId || (err && media)) &&
    <PlaybackDiagnosisView key={diagnosisId ?? playKey} requestId={diagnosisId} session={media ?? undefined}/>;
  /* 取播放地址失败后手动重试：递增即重新触发拉取 */
  const [panel, setPanel] = useState<SurfacePanel | null>(null);
  const [accelOpen, setAccelOpen] = useState(false);
  const accel = useMediaAcceleration(media, active, accelOpen || panel === "acceleration");
  const canControlEpisodes = active && !panel && !preparing && !controlsLocked;
  const remoteCurrentIndex = remoteEpisodes?.currentIndex;
  const remoteEpisodeLabel = remoteEpisodes?.currentLabel ?? "";
  const remoteEpisodeItems = remoteEpisodes?.items;
  const remotePrevious = !!(canControlEpisodes && remoteEpisodes?.previous);
  const remoteNext = !!(canControlEpisodes && remoteEpisodes?.next);
  const remoteSelectable = !!(canControlEpisodes && remoteEpisodes?.select);
  const remoteMore = !!(canControlEpisodes && remoteEpisodes?.loadMore);
  const remoteRate = active && !preparing ? rate : undefined;
  const nowPlaying = useMemo<RemotePlayback | null>(() => remoteEpisodeItems && title ? {
    id: crypto.randomUUID(), title, episodeLabel: remoteEpisodeLabel, currentIndex: remoteCurrentIndex,
    previous: remotePrevious, next: remoteNext, selectable: remoteSelectable, more: remoteMore, rate: remoteRate, episodes: remoteEpisodeItems,
  } : null, [title, remoteCurrentIndex, remoteEpisodeLabel, remoteEpisodeItems, remotePrevious, remoteNext, remoteSelectable, remoteMore, remoteRate]);
  const remoteState = useRef<RemotePlayback | null>(null);
  const remotePlayback = useRef<PlaybackHandler>(() => "电视当前没有可操作的播放器。");
  useEffect(() => {
    remoteState.current = nowPlaying;
    remotePlayback.current = async (action) => {
      if (!active) return "电视当前没有可操作的视频。";
      if (action.kind === "selectEpisode") {
        return remoteSelectable && remoteEpisodes?.select?.(action.index) ? "已请求切换分集。" : "当前无法选择该分集。";
      }
      if (action.kind === "loadEpisodes") {
        if (!remoteMore || !remoteEpisodes?.loadMore) return "当前没有更多可加载的分集。";
        remoteEpisodes.loadMore();
        return "正在加载更多分集。";
      }
      if (action.kind === "jumpEpisode") {
        if (!remoteEpisodes || !panels.episodes || preparing || controlsLocked || (panel && panel !== "episodes")) return "电视当前无法选集。";
        if (remoteEpisodes.jump?.(action.episode, action.season)) {
          setPanel(null);
          return "已请求切换分集。";
        }
        setPanel("episodes");
        return "当前片源无法唯一匹配这一集，请在电视上选集。";
      }
      if (action.kind === "setAutoNext") {
        if (!onRemoteAutoNext || preparing || !remoteEpisodes) return "电视当前没有可设置连播的分集。";
        onRemoteAutoNext(action.enabled);
        if (action.enabled && videoRef.current?.el()?.ended && remoteEpisodes.next) remoteEpisodes.next();
        return action.enabled ? "本次观看已开启连播。" : "电视将在本集播完后停止。";
      }
      if (action.kind === "favorite" || action.kind === "track") {
        return onRemoteLibrary?.(action.kind) ?? "电视当前没有可加入片库的作品。";
      }
      const video = videoRef.current;
      const element = video?.el();
      if (!video || !element || element.readyState === 0) return "电视当前没有可操作的视频。";
      switch (action.kind) {
        case "pause":
          video.pause();
          return "电视已暂停。";
        case "resume":
          try { await element.play(); }
          catch { return "电视未能继续播放。"; }
          return "电视已继续播放。";
        case "seek":
        case "seekTo":
        case "restart":
        case "skipIntro": {
          if (element.seekable.length === 0 || !Number.isFinite(element.duration)) return "当前视频不可调整进度。";
          let destination = 0;
          if (action.kind === "seek") destination = element.currentTime + action.seconds;
          if (action.kind === "seekTo") destination = action.seconds;
          if (action.kind === "skipIntro") {
            const intro = media?.playback.skip?.introEndSec;
            if (typeof intro !== "number" || !Number.isFinite(intro) || intro <= 0 || intro >= element.duration) return "当前片源没有可用的片头标记。";
            if (element.currentTime >= intro) return "电视已播过片头。";
            destination = intro;
          }
          const seekable = element.seekable;
          video.seek(Math.min(seekable.end(seekable.length - 1), Math.max(seekable.start(0), destination)));
          if (action.kind === "restart") {
            try { await element.play(); }
            catch { return "已回到开头，电视未能继续播放。"; }
            return "电视已从头播放。";
          }
          return action.kind === "skipIntro" ? "电视已跳过片头。" : `电视已跳到 ${fmtTime(element.currentTime)}。`;
        }
        case "setRate":
          changeRate(action.rate);
          return `电视已切到 ${action.rate}×。`;
        case "setMuted":
          setMuted(action.muted);
          video.mute(action.muted);
          return action.muted ? "电视已静音。" : "电视已开启声音。";
        case "setSubtitle": {
          if (action.mode === "off") {
            chooseSubtitle(-1);
            return "电视已关闭字幕。";
          }
          if (!subtitles?.length) return "当前视频没有可用字幕。";
          const index = action.mode === "zh"
            ? subtitles.findIndex(track => /^(?:zh|cmn|yue)(?:-|$)/iu.test(track.language ?? "") || /中文|简体|簡體|繁体|繁體|汉语|漢語|chinese/iu.test(track.label ?? ""))
            : subtitle >= 0 && subtitle < subtitles.length ? subtitle : Math.max(0, subtitles.findIndex(track => track.default));
          if (index < 0) return "当前视频没有中文字幕。";
          chooseSubtitle(index);
          return action.mode === "zh" ? "电视已打开中文字幕。" : "电视已打开字幕。";
        }
        case "playbackStatus":
          if (action.query === "episode") {
            const label = remoteEpisodeLabel || episodeLabel;
            const name = title ? `「${title}」` : "当前视频";
            return `电视正在观看${name}${label ? ` · ${label}` : ""}，进度 ${fmtTime(element.currentTime)}。`;
          }
          return Number.isFinite(element.duration) && element.duration > 0
            ? `电视当前视频还剩 ${fmtTime(element.duration - element.currentTime)}。` : "当前视频没有固定的结束时间。";
        case "episode": {
          const next = action.direction === "next";
          const change = action.playback
            ? (next ? remoteNext && remoteEpisodes?.next : remotePrevious && remoteEpisodes?.previous)
            : (next ? onNextEpisode : onPreviousEpisode);
          if (!change || panel) return "当前无法切换分集。";
          change();
          return "已请求切换分集。";
        }
        case "episodes":
          if (!panels.episodes) return "当前视频没有选集。";
          setPanel("episodes");
          return "电视已打开选集。";
        case "sources":
          if (!onRemoteSources) return "当前视频没有换源入口。";
          setPanel(null);
          onRemoteSources();
          return "电视已打开换源。";
      }
    };
  });
  const remoteRegistered = (isTv || desktopTvMode) && !!media && (active || !!nowPlaying);
  useEffect(() => {
    if (remoteRegistered) return registerRemotePlayback(action => remotePlayback.current(action), () => remoteState.current);
  }, [remoteRegistered]);
  const panelTitle = useId();
  useEffect(() => { if (panel && panel !== "more" && panel !== "proxy" && panel !== "acceleration") onPanelChange?.(panel); }, [panel, onPanelChange]);
  useEffect(() => { if (panel || !active) setAccelOpen(false); }, [panel, active]);
  useEffect(() => { setAccelOpen(false); }, [playKey]);
  const resumeAfterOverlay = useRef(false);
  useEffect(() => {
    if (!active) resumeAfterOverlay.current = autoPlay && !paused;
    else if (resumeAfterOverlay.current) { resumeAfterOverlay.current = false; videoRef.current?.play(); }
  }, [active]);
  useEffect(() => { if (playIntent && active) videoRef.current?.play(); }, [playIntent]);
  useEffect(() => { setPanel(null); setAccelOpen(false); if (active) store.setClean(false); wake(); }, [mode]);
  /* 续播：拿到时长后再 seek 一次（只对进入时那一条生效） */
  const theater = store.theater;
  const setTheater = store.setTheater;
  const fs = store.fs;
  const setFs = store.setFs;
  const clean = store.clean;
  const setClean = store.setClean;

  /* 追踪手机视口是否已处于物理/系统横屏状态（window.innerWidth > window.innerHeight） */
  const [vpLandscape, setVpLandscape] = useState(
    () => typeof window !== "undefined" && window.innerWidth > window.innerHeight,
  );

  /* 单击清屏 vs 双击暂停计时器 */
  const lastTapRef = useRef<{ time: number; timer: number | null }>({ time: 0, timer: null });
  const clearTapTimer = () => {
    if (lastTapRef.current.timer) {
      window.clearTimeout(lastTapRef.current.timer);
      lastTapRef.current.timer = null;
    }
  };

  /* 桌面与 TV：闲置 2.8s 自动隐藏播放器 UI（沉浸） */
  const [idle, setIdle] = useState(false);
  const idleRef = useRef(false);
  const pausedRef = useRef(paused); pausedRef.current = paused;
  const panelRef = useRef(panel); panelRef.current = panel;
  const idleTimer = useRef<number | undefined>(undefined);
  const hasActiveOverlay = () => !!playerRootRef.current?.querySelector("[data-tv-adjusting], .is-scrubbing, [role='menu']");
  const scheduleIdle = useCallback(() => {
    window.clearTimeout(idleTimer.current);
    if (!usesDesktopUi || !activeRef.current || preview || pausedRef.current || panelRef.current) return;
    idleTimer.current = window.setTimeout(() => {
      if (pausedRef.current || panelRef.current || hasActiveOverlay()) {
        scheduleIdle();
        return;
      }
      idleRef.current = true;
      setIdle(true);
    }, 2800);
  }, [usesDesktopUi, preview]);
  const wake = useCallback(() => {
    idleRef.current = false;
    setIdle(false);
    scheduleIdle();
  }, [scheduleIdle]);
  useEffect(() => {
    if (!usesDesktopUi || !active || preview || paused || panel) {
      window.clearTimeout(idleTimer.current);
      idleRef.current = false;
      setIdle(false);
      return undefined;
    }
    wake();
    return () => window.clearTimeout(idleTimer.current);
  }, [usesDesktopUi, active, preview, paused, panel, wake]);
  useEffect(() => {
    if (!isTv || !active || preview || controlsLocked || panel) return undefined;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.isComposing || e.altKey || e.ctrlKey || e.metaKey) return;
      if (!["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Enter"].includes(e.key)) return;
      const wasHidden = idleRef.current && !pausedRef.current && !hasActiveOverlay();
      wake();
      if (wasHidden && !e.repeat) {
        e.preventDefault();
        e.stopPropagation();
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [isTv, active, preview, controlsLocked, panel, wake]);
  const [fullscreen, setFullscreen] = useState(false);

  /* —— 移动端手势 & 竖屏横片缩放 —— */
  const [lockArmed, setLockArmed] = useState(false);
  const holdRef = useRef(false);
  const lockArmedRef = useRef(false);
  const [scrub, setScrub] = useState<{ pct: number; target: number } | null>(null);
  const scrubTarget = useRef<number | null>(null);
  /* 竖屏下横屏视频适应模式 + 双指无级缩放/平移 */
  const [portraitFit, setPortraitFit] = useState<"contain" | "cover">("contain");
  const [zoom, setZoom] = useState({ scale: 1, x: 0, y: 0, gesturing: false });
  const swipe = useVerticalSwipe(isTouch && active && !controlsLocked && !panel && zoom.scale <= 1.05, preview ? onPrevious : onPreviousEpisode, preview ? onNext : onNextEpisode);
  const pinchRef = useRef<{
    dist0: number; midX0: number; midY0: number; scale0: number; x0: number; y0: number;
  } | null>(null);
  /* 进度条拖动 */
  const barScrub = useRef(false);
  const [barPct, setBarPct] = useState<number | null>(null);
  const gesture = useRef<{
    x: number; y: number; startX: number; startY: number; t: number; timer: number | null;
    mode: "idle" | "hold" | "scrub" | "pan"; base: number; width: number; playing: boolean;
  } | null>(null);

  /* 倍速：长按 / 锁定 → 2.0x，否则用基准倍速 */
  const effRate = holdSpeed || speedLock ? 2 : rate;
  /* 进度条显示百分比（拖动时用拖动值） */
  const barProgress = barPct ?? (duration ? time / duration : 0);
  /* 是否为横屏视频（16:9 等宽大于高） */
  const isLandscapeVideo = vsize.w > vsize.h && vsize.h > 0;

  /* 借鉴 stclock1988/hghub-ios (PlayerView.swift keepPlayingThroughTransition)：
     iOS 在横竖屏几何旋转或全屏视图层级切换期间，系统底层 AVPlayer / WebKit 视频层可能被短暂挂起暂停。
     在过渡窗口期内分批重申 play()，确保旋转/全屏切换不中断播放。 */
  const keepPlayingTimers = useRef<number[]>([]);
  const keepPlayingThroughTransition = useCallback(() => {
    keepPlayingTimers.current.forEach((id) => window.clearTimeout(id));
    keepPlayingTimers.current = [];
    const el = videoRef.current?.el();
    const shouldPlay = el ? !el.paused : !paused;
    if (!shouldPlay) return;
    for (const delay of [50, 150, 300, 500, 800, 1200]) {
      const tid = window.setTimeout(() => {
        const v = videoRef.current?.el();
        if (v && v.paused && !v.ended) {
          videoRef.current?.play();
        }
      }, delay);
      keepPlayingTimers.current.push(tid);
    }
  }, [paused]);

  useEffect(() => () => {
    keepPlayingTimers.current.forEach((id) => window.clearTimeout(id));
  }, []);

  /* 监听手机屏幕横竖屏变化：物理横置手机时自动进入全屏，竖回时自动退出全屏 */
  useEffect(() => {
    if (!isTouch) return undefined;
    const onViewportChange = () => {
      const isLand = window.innerWidth > window.innerHeight;
      setVpLandscape((prev) => {
        if (prev !== isLand && active && !preview) {
          setFs(isLand);
          keepPlayingThroughTransition();
        }
        return isLand;
      });
    };
    window.addEventListener("resize", onViewportChange);
    window.addEventListener("orientationchange", onViewportChange);
    return () => {
      window.removeEventListener("resize", onViewportChange);
      window.removeEventListener("orientationchange", onViewportChange);
    };
  }, [isTouch, active, preview, setFs, keepPlayingThroughTransition]);

  /* 进入 / 退出全屏：对横屏视频直接调用原生屏幕方向切换，让手机系统界面真正横过来 */
  const enterFs = useCallback(() => {
    keepPlayingThroughTransition();
    setClean(false);
    setFs(true);
  }, [setClean, setFs, keepPlayingThroughTransition]);

  const exitFs = useCallback(() => {
    keepPlayingThroughTransition();
    setClean(false);
    setFs(false);
  }, [setClean, setFs, keepPlayingThroughTransition]);

  /* Keep Activity orientation and immersive system bars in step with playback. */
  useEffect(() => {
    if (!isTouch || preview || !active || !fs || !isLandscapeVideo) return;
    let live = true;
    void setMobileOrientation(true).catch(() => { if (live) setHint("无法切换屏幕方向，请重试"); });
    return () => { live = false; void setMobileOrientation(false).catch(() => {}); };
  }, [isTouch, preview, active, fs, isLandscapeVideo]);


  const go=(delta:number)=>{ if(!active || controlsLocked || panel) return; if(preview) delta>0 ? onNext?.() : onPrevious?.(); else delta>0 ? onNextEpisode?.() : onPreviousEpisode?.(); };
  const onTimeTick=(t:number)=>{ if(!barScrub.current && gesture.current?.mode!=="scrub")setTime(t); onPosition(t,videoRef.current?.el()?.duration); };
  const onDurationTick=(d:number)=>setDuration(d);
  useEffect(()=>{setTime(position);setDuration(0);setErr("");setZoom({scale:1,x:0,y:0,gesturing:false});},[playKey]);
  useEffect(()=>()=>{clearTapTimer();if(activeRef.current){store.setClean(false);store.setFs(false);}},[]);
  useEffect(()=>{videoRef.current?.rate(effRate);},[effRate,playKey]);
  useEffect(()=>{if(!panel || !active)return;return registerBackHandler(()=>{setPanel(null);return true;},10);},[panel,active]);
  useEffect(()=>{const sync=()=>setFullscreen(!!document.fullscreenElement);document.addEventListener("fullscreenchange",sync);return()=>document.removeEventListener("fullscreenchange",sync);},[]);
  const toggleFull=()=>{const el=boxRef.current?.parentElement?.parentElement;if(document.fullscreenElement)void document.exitFullscreen();else void el?.requestFullscreen().catch(()=>toast("当前环境无法进入全屏"));};
  useEffect(()=>{
    if(!active || controlsLocked || isTv)return;
    const key=(e:KeyboardEvent)=>{
      if(e.defaultPrevented || document.querySelector("dialog[open]") || (e.target as HTMLElement).closest("input,textarea,select,button,[contenteditable=true]"))return;
      if(panel){if(e.key==="Escape"){e.preventDefault();setPanel(null);}return;}
      switch(e.key.toLowerCase()){
        case "arrowdown":e.preventDefault();go(1);break;case "arrowup":e.preventDefault();go(-1);break;
        case " ":e.preventDefault();videoRef.current?.toggle();break;
        case "arrowleft":e.preventDefault();videoRef.current?.seek(time-5);break;case "arrowright":e.preventDefault();videoRef.current?.seek(time+5);break;
        case "pageup":if(!preview){e.preventDefault();onPreviousEpisode?.();}break;case "pagedown":if(!preview){e.preventDefault();onNextEpisode?.();}break;
        case "m":setMuted(v=>!v);break;case "t":break;case "f":isDesktop?toggleFull():(fs?exitFs():enterFs());break;
        case "c":if(panels.comments)setPanel("comments");break;case "e":if(preview)onOpenDetail?.();else if(panels.episodes)setPanel("episodes");break;
      }
      wake();
    };window.addEventListener("keydown",key);return()=>window.removeEventListener("keydown",key);
  },[active,controlsLocked,panel,time,onNext,onPrevious,fs,preview,onNextEpisode,onPreviousEpisode]);
  const downloadTrackSelection = useMemo(
    () => !media || media.format === "progressive" || !(subtitles?.length || audioTracks?.length)
      ? undefined
      : { subtitle: subtitles?.[subtitle]?.id ?? null, audio: audioTrack?.id ?? null },
    [media, subtitles, subtitle, audioTracks, audioTrack],
  );
  const downloadController = useMediaDownload(
    media?.playback.downloadable ? media : null,
    title,
    downloadTrackSelection,
    episodeLabel || undefined,
  );
  const downloadPct = downloadController.item ? downloadPercent(downloadController.item) : null;
  const triggerDownload = () => {
    if (!media?.playback.downloadable) return;
    if (!downloadController.item) {
      void downloadController.start().then(added => {
        if (!added) return;
        toast(added.state === "complete" ? "已离线保存" : "已开启边下边播下载");
      });
    } else {
      setPanel("playback");
    }
  };
  const showDetails = () => { if (isTouch && fs) { setPanel('detail'); return; } setPanel(null); if (onOpenDetail) onOpenDetail(); else setPanel("detail"); };
  const panelContent=panel && <><header className="legacy-panel-heading"><h2 id={panelTitle}>{{detail:"作品详情",episodes:"选集",comments:"评论",playback:"画质与线路",proxy:"代理设置",acceleration:"多连接加速",more:"更多播放选项"}[panel]}</h2><button type="button" className="hg-panel-close" aria-label="关闭面板" onClick={()=>setPanel(null)}><IClose size={18}/></button></header><div className="legacy-panel-body">
    {panel === "more" ? <div className="hg-more-menu">
      <div className="hg-more-shortcuts">
        <Button size="sm" onClick={showDetails}><IList size={16}/>作品详情</Button>
        {onFavorite && <Button size="sm" onClick={onFavorite} aria-label={favorite?"取消本地收藏":"本地收藏"} aria-pressed={favorite}>{favorite ? <IHeartF size={16}/> : <IHeart size={16}/>}收藏</Button>}
        {media?.playback.downloadable && (
          <Button size="sm" disabled={downloadController.busy} onClick={triggerDownload}>
            {downloadController.item?.state === "complete" ? <ICheck size={16}/> : <IDownload size={16}/>}
            {downloadController.item?.state === "complete"
              ? "已下载"
              : downloadController.item && (downloadController.item.state === "running" || downloadController.item.state === "queued")
                ? `下载中${downloadPct !== null ? ` ${downloadPct}%` : ""}`
                : "下载视频"}
          </Button>
        )}
        {panels.playback && <Button size="sm" onClick={()=>setPanel("playback")}><ISettings size={16}/>画质与线路</Button>}
        <Button size="sm" onClick={()=>setPanel("proxy")}><ILink size={16}/>代理设置</Button>
        {panels.comments && <Button size="sm" onClick={()=>setPanel("comments")}><ICommentF size={16}/>评论</Button>}
      </div>
      <label>播放速度<GlassNativeSelect forcedTheme="dark" aria-label="播放速度" value={rate} onChange={e=>changeRate(Number(e.target.value))}>{playbackRates.map(v=><option key={v} value={v}>{v}×{v===1?" · 正常":""}</option>)}</GlassNativeSelect></label>
      <label>音量<RangeSlider theme="dark" size="sm" label="" ariaLabel="音量" showValue={false} min={0} max={100} step={1} value={muted?0:Math.round(volume*100)} onChange={v=>{setMuted(false);setVolume(v/100);}} className="w-[132px] shrink-0"/></label>
      <PlayerProxyQuickSelect pluginId={pluginId}/>
      {!isTv && <div className="hg-more-actions">
        <Button size="sm" onClick={()=>{setPanel(null);lockControls();}}><ILockF size={16}/>锁定控制</Button>
      </div>}
      <details className="hg-more-help">
        <summary>操作说明</summary>
        <p>{isTv ? "方向键移动 · 确认键选择 · 确认进度条后用左右键快退或快进" : isDesktop ? "空格 播放/暂停 · ← → 快退/快进 · M 静音 · F 全屏 · E 选集" : "单击显示/隐藏控制 · 双击播放/暂停 · 横滑调整进度 · 长按临时倍速 · 双指缩放画面"}</p>
      </details>
      {onBack&&<Button size="sm" onClick={onBack}><IBack size={16}/>退出播放</Button>}
    </div> : panel === "proxy" ? <PlayerProxyPanel pluginId={pluginId} onRetry={onRetry ? () => { setErr(""); onRetry(); } : undefined}/> : panel === "acceleration" ? <MediaAccelerationPanel controller={accel} onOpenProxy={() => setPanel("proxy")}/> : panels[panel]}
    {panel==="playback"&&!!subtitles?.length&&<label className="flex flex-col gap-2 mt-4">字幕<GlassNativeSelect forcedTheme="dark" aria-label="字幕" value={subtitle} onChange={e=>chooseSubtitle(Number(e.target.value))}><option value={-1}>字幕关闭</option>{subtitles.map((t,i)=><option key={t.url} value={i}>{t.label||t.language||`字幕 ${i+1}`}</option>)}</GlassNativeSelect></label>}
    {panel === "playback" && !!audioTracks?.length && <label className="flex flex-col gap-2 mt-4">
      音轨
      <GlassNativeSelect forcedTheme="dark" aria-label="音轨" value={audioTrack?.id ?? ""} onChange={e => chooseAudio(e.target.value)}>
        <option value="">视频原声</option>
        {audioTracks.map((track, index) => <option key={track.id} value={track.id}>{track.label || track.language || "音轨 " + (index + 1)}</option>)}
      </GlassNativeSelect>
      {audioTrack && audioLoadingUrl === audioTrack.url && <span role="status">音轨加载中…</span>}
    </label>}
    {panel === "playback" && media?.playback.downloadable && <SaveOffline key={playKey}
      media={media} title={title} episodeLabel={episodeLabel || undefined} trackSelection={downloadTrackSelection} controller={downloadController}/>}
    {panel === "playback" && <div className="mt-4"><Button size="sm" onClick={() => setPanel("proxy")}><ILink size={16}/>代理设置</Button></div>}
  </div></>;
  /* —— 双指捏合缩放 & 平移（Pinch-to-Zoom & Pan） —— */
  const cancelSingleGesture = () => {
    swipe.cancel();
    clearTapTimer();
    const g = gesture.current;
    if (g?.timer) window.clearTimeout(g.timer);
    gesture.current = null;
    if (holdRef.current) {
      holdRef.current = false;
      setHoldSpeed(false);
    }
    lockArmedRef.current = false;
    setLockArmed(false);
    setScrub(null);
    scrubTarget.current = null;
  };

  const onTouchStart = (e: React.TouchEvent<HTMLDivElement>) => {
    if (!isTouch || controlsLocked || panel) return;
    if (e.touches.length === 2) {
      cancelSingleGesture();
      const t0 = e.touches[0];
      const t1 = e.touches[1];
      const dist0 = Math.max(12, Math.hypot(t1.clientX - t0.clientX, t1.clientY - t0.clientY));
      const midX0 = (t0.clientX + t1.clientX) / 2;
      const midY0 = (t0.clientY + t1.clientY) / 2;
      pinchRef.current = {
        dist0,
        midX0,
        midY0,
        scale0: zoom.scale,
        x0: zoom.x,
        y0: zoom.y,
      };
    }
  };

  const onTouchMove = (e: React.TouchEvent<HTMLDivElement>) => {
    if (!isTouch || controlsLocked) return;
    if (e.touches.length === 2 && pinchRef.current) {
      const p = pinchRef.current;
      const t0 = e.touches[0];
      const t1 = e.touches[1];
      const dist = Math.max(12, Math.hypot(t1.clientX - t0.clientX, t1.clientY - t0.clientY));
      const midX = (t0.clientX + t1.clientX) / 2;
      const midY = (t0.clientY + t1.clientY) / 2;
      const nextScale = Math.max(0.85, Math.min(3.5, p.scale0 * (dist / p.dist0)));
      const rawDx = midX - p.midX0;
      const rawDy = midY - p.midY0;
      const dx = rawDx;
      const dy = rawDy;
      const maxX = Math.max(0, (nextScale - 1) * window.innerWidth * 0.55);
      const maxY = Math.max(0, (nextScale - 1) * window.innerHeight * 0.55);
      const nextX = Math.max(-maxX, Math.min(maxX, p.x0 + dx));
      const nextY = Math.max(-maxY, Math.min(maxY, p.y0 + dy));
      setZoom({ scale: nextScale, x: nextX, y: nextY, gesturing: true });
    }
  };

  const onTouchEnd = (e: React.TouchEvent<HTMLDivElement>) => {
    if (!isTouch) return;
    if (pinchRef.current && e.touches.length < 2) {
      pinchRef.current = null;
      setZoom((prev) =>
        prev.scale < 1.08
          ? { scale: 1, x: 0, y: 0, gesturing: false }
          : { ...prev, gesturing: false },
      );
    }
  };

  /* —— 长按 2x（上滑锁定） / 横拖定位 / 单击清屏 / 双击暂停 —— */
  const onDown = (e: React.PointerEvent<HTMLDivElement>) => {
    if (!isTouch || controlsLocked || !active || panel || swipe.locked.current || !e.isPrimary || pinchRef.current || gesture.current || e.button !== 0) return;
    if ((e.target as HTMLElement).closest('button,a,input,select,textarea,[role=dialog]')) return;
    const el = e.currentTarget;
    const span = el.clientWidth || 1;
    try { el.setPointerCapture(e.pointerId); } catch { /* ignore */ }
    const g = {
      x: e.clientX, y: e.clientY, startX: e.clientX, startY: e.clientY,
      t: Date.now(), base: time, width: span,
      playing: videoRef.current?.el()?.paused === false,
      mode: "idle" as "idle" | "hold" | "scrub" | "pan",
      timer: window.setTimeout(() => {
        const cur = gesture.current;
        if (!cur || cur.mode !== "idle" || pinchRef.current) return;
        clearTapTimer();
        cur.mode = "hold";
        holdRef.current = true;
        setHoldSpeed(true);
        setLockArmed(false);
        lockArmedRef.current = false;
        try { navigator.vibrate?.(25); } catch { /* ignore */ }
      }, 380) as unknown as number,
    };
    gesture.current = g;
  };

  const onMove = (e: React.PointerEvent<HTMLDivElement>) => {
    if (pinchRef.current) {
      cancelSingleGesture();
      return;
    }
    const g = gesture.current;
    if (!g || !isTouch || !e.isPrimary) return;
    const rawDx = e.clientX - g.x;
    const rawDy = e.clientY - g.y;
    const dx = rawDx;
    const dy = rawDy;

    /* 长按中：上滑 64px 进入「松开即锁定」 */
    if (g.mode === "hold") {
      const upDist = g.startY - e.clientY;
      const armed = upDist > 64;
      if (armed !== lockArmedRef.current) {
        lockArmedRef.current = armed;
        setLockArmed(armed);
      }
      return;
    }

    if (g.mode === "idle") {
      if (Math.abs(dx) > 16 && Math.abs(dx) > Math.abs(dy) * 1.2) {
        clearTapTimer();
        if (g.timer) window.clearTimeout(g.timer);
        g.mode = "scrub";
      } else if (Math.abs(dy) > 16) {
        clearTapTimer();
        if (g.timer) window.clearTimeout(g.timer);
        g.mode = "pan";
        swipe.move(dy, boxRef.current?.clientHeight || window.innerHeight);
      }
      return;
    }

    if (g.mode === 'pan') swipe.move(dy, boxRef.current?.clientHeight || window.innerHeight);
    if (g.mode === "scrub") {
      const total = duration || 0;
      if (!total) return;
      const target = Math.max(0, Math.min(total - 0.2, g.base + (dx / g.width) * total));
      scrubTarget.current = target;
      setScrub({ pct: (target / total) * 100, target });
    }
  };

  const onUp = (e?: React.PointerEvent<HTMLDivElement>, cancelled = false) => {
    if (pinchRef.current) return;
    const g = gesture.current;
    gesture.current = null;
    if (!g) return;
    if (g.timer) window.clearTimeout(g.timer);

    if (g.mode === "hold") {
      holdRef.current = false;
      setHoldSpeed(false);
      if (!cancelled && lockArmedRef.current) {
        setSpeedLock(true);
        toast("已锁定 2.0x 倍速 · 点顶部标签解除", "info");
      }
      lockArmedRef.current = false;
      setLockArmed(false);
      return;
    }
    if (g.mode === "scrub") {
      const target = scrubTarget.current;
      setScrub(null);
      scrubTarget.current = null;
      if (!cancelled && target != null) {
        setErr("");
        setTime(target);
        videoRef.current?.seek(target, "mobile_gesture");
      }
      if (g.playing && active) videoRef.current?.play();
      return;
    }

    if (g.mode === 'pan') {
      if (!cancelled && e) swipe.finish(e.clientY - g.startY, Date.now() - g.t, boxRef.current?.clientHeight || window.innerHeight);
      else swipe.cancel();
      return;
    }
    if (cancelled || g.mode !== "idle") return;
    const moveDist = e ? Math.hypot(e.clientX - g.x, e.clientY - g.y) : 0;
    if (Date.now() - g.t < 260 && moveDist < 16) {
      const now = Date.now();
      if (now - lastTapRef.current.time < 280) {
        // 双击屏幕：切换暂停 / 播放
        clearTapTimer();
        lastTapRef.current.time = 0;
        videoRef.current?.toggle();
      } else {
        // 单击屏幕：切换清屏模式（消除或恢复所有界面控件，只显示视频内容）
        lastTapRef.current.time = now;
        clearTapTimer();
        lastTapRef.current.timer = window.setTimeout(() => {
          lastTapRef.current.timer = null;
          setClean((c) => !c);
        }, 250) as unknown as number;
      }
    }
  };

  useEffect(() => {
    if (!active || controlsLocked) onUp(undefined, true);
    // Cancel pending gestures when the page is hidden or controls are locked.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active, controlsLocked, isTv]);

  useEffect(() => () => {
    if (gesture.current?.timer) window.clearTimeout(gesture.current.timer);
    gesture.current = null;
  }, [playKey]);

  const lockControls = () => { setPanel(null); setControlsLocked(true); };

  /* 长按倍速 / 双指缩放 / 全屏期间禁止外层列表原生滚动 */
  useEffect(() => {
    if (!isTouch) return undefined;
    const el = boxRef.current;
    if (!el) return undefined;
    const fn = (e: TouchEvent) => {
      if ((e.target as HTMLElement).closest('[role=dialog]')) return;
      if (holdRef.current || pinchRef.current || fs || e.touches.length >= 2) {
        e.preventDefault();
      }
    };
    el.addEventListener("touchmove", fn, { passive: false });
    return () => el.removeEventListener("touchmove", fn);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [isTouch, fs]);

  /* —— 进度条拖动：系统旋转后的视口仍直接使用 X 轴坐标 —— */
  const barPctAt = (barEl: HTMLElement | null, clientX: number, _clientY: number) => {
    const r = barEl?.getBoundingClientRect();
    if (!r) return null;
    const span = r.width;
    if (!span) return null;
    const raw = (clientX - r.left) / span;
    return Math.max(0, Math.min(1, raw));
  };
  const barSeekTo = (barEl: HTMLElement | null, clientX: number, clientY: number) => {
    const pct = barPctAt(barEl, clientX, clientY);
    if (pct == null) return null;
    setBarPct(pct);
    return pct;
  };
  const onBarDown = (e: React.PointerEvent<HTMLDivElement>) => {
    e.stopPropagation();
    barScrub.current = true;
    const el = e.currentTarget as HTMLElement;
    try { el.setPointerCapture(e.pointerId); } catch { /* ignore */ }
    barSeekTo(el, e.clientX, e.clientY);
  };
  const onBarMove = (e: React.PointerEvent<HTMLDivElement>) => {
    if (!barScrub.current) return;
    e.stopPropagation();
    barSeekTo(e.currentTarget as HTMLElement, e.clientX, e.clientY);
  };
  const onBarUp = (e: React.PointerEvent<HTMLDivElement>) => {
    if (!barScrub.current) return;
    barScrub.current = false;
    e.stopPropagation();
    const pct = barPctAt(e.currentTarget as HTMLElement, e.clientX, e.clientY) ?? barPct;
    setBarPct(null);
    if (pct != null && duration > 0) {
      const target = Math.max(0, Math.min(duration - 0.15, pct * duration));
      setErr("");
      setTime(target);
      videoRef.current?.seek(target, "mobile_bar");
    }
  };

  const effectiveFit: "contain" | "cover" = usesDesktopUi
    ? "contain"
    : isLandscapeVideo
      ? (fs || vpLandscape ? "contain" : portraitFit)
      : (vpLandscape ? "contain" : "cover");
  const openEpisodes = panels.episodes ? () => setPanel("episodes") : undefined;
  const playbackButtons = {
    isTv,
    paused,
    onToggle: () => videoRef.current?.toggle(),
    onPrevious: preview ? undefined : onPreviousEpisode,
    onNext: preview ? undefined : onNextEpisode,
    onEpisodes: preview ? undefined : openEpisodes,
    handoff: handoff.trigger,
  };

  return (
    <div className="hg-swipe-viewport absolute inset-0 overflow-hidden bg-black">
      {isTouch && swipe.offset !== 0 && [previousPreview, nextPreview].map((item, i) => <div key={i} aria-hidden="true" className="hg-swipe-neighbor" style={{transform:'translate3d(0,' + (swipe.offset + (i ? swipe.height : -swipe.height)) + 'px,0)',transition:swipe.settling?'transform 220ms cubic-bezier(.2,.7,.2,1)':'none'}}>
        <CoverImage src={item?.poster} pending={item?.posterPending}/><strong>{item?.title || (i ? '加载下一条…' : '上一条')}</strong>
      </div>)}
    <div
      ref={playerRootRef}
      style={{touchAction:isTouch&&!panel?'none':undefined,transform:swipe.offset ? 'translate3d(0,' + swipe.offset + 'px,0)' : undefined,transition:swipe.settling?'transform 220ms cubic-bezier(.2,.7,.2,1)':'none'}}
      className={`hg-player-ui mode-${preview ? "preview" : "full"} absolute inset-0 overflow-hidden bg-black player-root ${controlsLocked ? "is-locked" : ""} ${usesDesktopUi ? "player-surface" : ""} ${theater ? "is-theater" : ""} ${!preview && usesDesktopUi && idle && !paused && !panel && !accelOpen ? "is-idle" : ""}`}
      onTouchStart={onTouchStart} onTouchMove={onTouchMove} onTouchEnd={onTouchEnd} onTouchCancel={onTouchEnd}
      onPointerDownCapture={usesDesktopUi && active && !preview ? wake : undefined}
      onFocusCapture={isTv && active && !preview ? wake : undefined}
      onPointerDown={onDown} onPointerMove={e => { if (usesDesktopUi) wake(); else onMove(e); }}
      onPointerUp={e=>onUp(e,false)} onPointerCancel={e=>onUp(e,true)} onLostPointerCapture={e=>onUp(e,true)}>
      <div className="absolute inset-0" inert={controlsLocked}>
      <div ref={boxRef} onWheel={e=>{
        if(!preview || !isDesktop || controlsLocked || panel || fs || Math.abs(e.deltaY)<35 || Date.now()-lastWheel.current<700 || (e.target as HTMLElement).closest("button,input,select"))return;
        lastWheel.current=Date.now();go(e.deltaY>0?1:-1);
      }}
        className="absolute inset-0 overflow-hidden">
        {[playKey].map((vid) => {
          const isActive = true;
          return (
            <section
              key="surface"
              style={!isActive && fs ? { display: "none" } : undefined}
              className={`relative w-full h-full snap-start snap-always ${fs && isActive ? "" : "overflow-hidden"}`}>
              {isActive && playUrl ? (
                <div className={isTouch && fs ? "fs-immersive" : "absolute inset-0"}>
                  <div
                    className="absolute inset-0 overflow-hidden"
                    style={{ touchAction: "none" }}>
                    <VideoSurface
                      ref={videoRef}
                      media={media!} position={position} initialHandoff={initialHandoff}
                      subtitle={subtitles?.[subtitle] ?? null} onSubtitleError={() => toast("ASS 字幕载入失败")}
                      audioTrack={audioTrack} onAudioState={onAudioState}
                      backgroundPlayback={prefs.backgroundPlayback && isTauri() && !isAndroidTv &&
                        (platform === "android" || platform === "ios" && media!.format !== "dash")}
                      backgroundTitle={title}
                      onBackgroundError={() => toast("设备无法继续后台播放")}
                      poster={fs ? undefined : posterUrl}
                      autoPlay={autoPlay}
                      active={active}
                      
                      muted={muted}
                      volume={volume}
                      rate={effRate}
                      fit={effectiveFit}
                      scale={zoom.scale}
                      panX={zoom.x}
                      panY={zoom.y}
                      isGesturing={zoom.gesturing}
                      onClick={() => { if (usesDesktopUi) { wake(); videoRef.current?.toggle(); } }}
                      onTime={onTimeTick}
                      onDuration={onDurationTick}
                      onSize={(w, h) => setVsize({ w, h })}
                      onPlaying={() => { setPhase('playing'); setErr(""); onPlaying?.(); }}
                      onPause={() => { setPhase('paused'); onStopped?.(); }}
                      onWaiting={() => { setPhase('loading'); onWaiting?.(); }}
                      onEnded={onEnded} onBuffered={setBuffered}
                      onBuffer={onBuffer}
                      onError={() => { setErr("播放失败"); onFailure(); }}
                    />
                  </div>

                  {/* 横拖定位浮层 */}
                  {isTouch && scrub && (
                    <div className="absolute inset-0 z-30 flex flex-col items-center justify-center pointer-events-none" style={{ background: "rgba(0,0,0,.25)" }}>
                      <span className="text-[26px] font-bold hg-ink tabular-nums hg-ov-shadow">{fmtTime(scrub.target)}</span>
                      <span className="text-[11px] hg-ink-4 mt-1 tabular-nums">/ {fmtTime(duration)}</span>
                      <div className="mt-4 w-[62%] h-[3px] rounded-full overflow-hidden" style={{ background: "rgba(255,255,255,.25)" }}>
                        <div className="h-full bg-white" style={{ width: `${scrub.pct}%` }} />
                      </div>
                    </div>
                  )}

                  {/* 暂停 / 缓冲 / 报错恢复 */}
                  {paused && !err && (!isTv || preview) && (
                    <div className="absolute inset-0 z-10 flex items-center justify-center pointer-events-none">
                      <button type="button" aria-label="播放" onClick={()=>videoRef.current?.play()} className="hg-player-center-play pointer-events-auto w-20 h-20 flex items-center justify-center">
                        <IPlayF size={56} className="ml-1" />
                      </button>
                    </div>
                  )}
                  {waiting && !err && <PlaybackLoading buffering={buffering}/>}
                  {err && (
                    <div className="absolute inset-0 z-30 flex items-center justify-center pointer-events-none">
                      <div className="rounded-xl p-5 flex flex-col items-center gap-3 text-[13px] hg-ink-2 pointer-events-auto" style={{ background: "rgba(0,0,0,.74)" }}>
                        <span>视频暂时无法加载</span>
                        <span className="text-[10.5px] hg-ink-4 max-w-[240px] text-center break-all">{error || err}</span>
                        {playbackDiagnosis}
                        <div className="flex items-center gap-2">
                          <Button variant="primary" size="sm"
                            onClick={() => { setErr(""); onRetry?.(); }}>
                            重新加载
                          </Button>
                          <Button size="sm" onClick={() => setPanel("proxy")}>
                            代理设置
                          </Button>
                        </div>
                      </div>
                    </div>
                  )}

                  {/* 移动端：倍速状态 / 锁定提示 */}
                  {isTouch && (!clean || holdSpeed) && (holdSpeed || speedLock || rate !== 1) && (
                    <button
                      onClick={() => {
                        if (speedLock) { setSpeedLock(false); toast("已解除倍速锁定", "info"); }
                        else if (rate !== 1 && !holdSpeed) setRate(1);
                      }}
                      className={`absolute left-1/2 -translate-x-1/2 z-30 flex items-center gap-1.5 px-3.5 h-8 rounded-full text-[12px] font-bold elev-2 pressable ${speedLock ? "hg-media-glass-action" : "hg-chip hg-gold"}`}
                      style={{ top: vpLandscape ? 14 : "calc(var(--sat, 0px) + 54px)" }}>
                      <IBoltF size={13} />
                      {effRate}x {speedLock ? "已锁定 · 点按解除" : holdSpeed ? "倍速中 · 松开恢复" : "倍速"}
                    </button>
                  )}
                  {isTouch && holdSpeed && (
                    <div
                      className={`absolute left-1/2 -translate-x-1/2 z-30 flex items-center gap-2 px-4 h-10 rounded-xl elev-2 transition-all duration-200 ${lockArmed ? "hg-media-glass-action scale-110" : "hg-chip-strong hg-ink-2"}`}
                      style={{ top: "38%" }}>
                      <ILockF size={16} />
                      <span className="text-[12.5px] font-bold">{lockArmed ? "松开锁定 2.0x" : "上滑到此锁定倍速"}</span>
                    </div>
                  )}

                  {/* 移动端：沉浸全屏控制栏（清屏 clean 模式下隐藏，单击屏幕可呼出/隐藏） */}
                  {isTouch && fs && !clean && !controlsLocked && (
                    <>
                      <div className="absolute right-4 z-40 flex items-center gap-1"
                        style={{ top: vpLandscape ? 14 : "calc(var(--sat, 0px) + 8px)" }}>
                        <button type="button" onClick={lockControls} aria-label="锁定播放控制" title="锁定播放控制" aria-pressed={false}
                          className="player-control !w-10 !h-10 !px-0">
                          <ILockF size={18} />
                        </button>
                        {preview && openEpisodes && <button type="button" aria-label="选集" onClick={openEpisodes} className="player-control !w-10 !h-10 !px-0"><IList size={19}/></button>}
                        <MediaAccelerationIconButton controller={accel} size={19} className="player-control !w-10 !h-10 !px-0" onClick={() => setPanel("acceleration")} />
                        <button type="button" aria-label="更多" onClick={()=>setPanel("more")} className="player-control !w-10 !h-10 !px-0"><IMore size={20}/></button>
                      </div>
                      {zoom.scale > 1.05 && (
                        <button
                          type="button"
                          onClick={() => setZoom({ scale: 1, x: 0, y: 0, gesturing: false })}
                          className="player-control absolute left-4 z-40 !h-8 !px-2.5 text-[12px] font-semibold"
                          style={{ top: vpLandscape ? 14 : "calc(var(--sat, 0px) + 8px)" }}>
                          还原缩放 ({zoom.scale.toFixed(1)}x)
                        </button>
                      )}
                      <div className="desktop-controls hg-mobile-controls" onPointerDown={e => e.stopPropagation()}>
                        <div className="hg-player-times">
                          <span>{fmtTime(time).padStart(5, "0")}</span><span>{fmtTime(duration).padStart(5, "0")}</span>
                        </div>
                        <div className={`desktop-seek${barPct !== null ? " is-scrubbing" : ""}`} style={{ touchAction: "none" }}
                          onPointerDown={onBarDown} onPointerMove={onBarMove} onPointerUp={onBarUp} onPointerCancel={onBarUp}>
                          <div className="desktop-seek-track">
                            <span className="desktop-seek-played" style={{ width: `${barProgress * 100}%` }} />
                          </div>
                          {barPct !== null && (
                            <div className="absolute left-1/2 -translate-x-1/2 -top-8 px-2.5 py-1 rounded-md hg-chip-strong text-[12px] font-bold tabular-nums whitespace-nowrap">
                              {fmtTime(barPct * (duration || 0))} / {fmtTime(duration)}
                            </div>
                          )}
                        </div>
                        <div className="desktop-control-row">
                          <PlaybackButtons {...playbackButtons}/>
                          <div className="player-options">
                            <button className={`player-control player-speed ${effRate !== 1 ? "is-on" : ""}`}
                              aria-label={`倍速 ${effRate}x`} onClick={() => {
                                if (speedLock) { setSpeedLock(false); return; }
                                const seq = [1, 1.25, 1.5, 2];
                                const idx = seq.indexOf(rate);
                                setRate(seq[(idx + 1) % seq.length]);
                              }}>
                              <IBoltF size={12} />{effRate}x
                            </button>
                            <button className="player-control" onClick={exitFs} aria-label="退出全屏"><ICompress size={20}/></button>
                          </div>
                        </div>
                      </div>
                    </>
                  )}
                </div>
              ) : (
                <div className="absolute inset-0">
                  <CoverImage src={posterUrl} pending={posterPending} className="w-full h-full object-contain"/>
                  <div className="absolute inset-0" style={{ background: "rgba(0,0,0,.25)" }} />
                  {!error && <PlaybackLoading/>}
                </div>
              )}

              {/* 取不到播放地址时播放器不会创建，错误提示要放在播放器外面，否则只会停在封面 */}
              {isActive && !playUrl && !!error && (
                <div className="absolute inset-0 z-30 flex items-center justify-center pointer-events-none">
                  <div className="rounded-xl p-5 flex flex-col items-center gap-3 text-[13px] hg-ink-2 pointer-events-auto" style={{ background: "rgba(0,0,0,.74)" }}>
                    <span>视频暂时无法加载</span>
                    <span className="text-[10.5px] hg-ink-4 max-w-[240px] text-center break-all">{error || err}</span>
                    {playbackDiagnosis}
                    <div className="flex items-center gap-2">
                      <Button variant="primary" size="sm"
                        onClick={() => { setErr(""); setPhase('loading'); onRetry?.(); }}>
                        重新加载
                      </Button>
                      <Button size="sm" onClick={() => setPanel("proxy")}>
                        代理设置
                      </Button>
                    </div>
                  </div>
                </div>
              )}

              {/* 渐变压暗，保证文字可读（清屏模式下不加压暗遮罩，只显示纯视频内容） */}
              {preview && !fs && !clean && (
                <div className="absolute inset-0 pointer-events-none"
                  style={{ background: "linear-gradient(0deg, rgba(8,11,15,.86) 0, rgba(11,14,20,.18) 26%, transparent 48%)" }} />
              )}

              {/* 竖屏下观看横屏视频：快捷「放大铺满 / 完整显示 / 全屏横屏」与双指缩放复位胶囊 */}
              {isActive && !fs && !clean && isTouch && ((!preview && isLandscapeVideo) || zoom.scale > 1.05) && (
                <div
                  className="absolute left-1/2 -translate-x-1/2 z-20 flex items-center gap-2"
                  style={{ top: "64%" }}>
                  {!preview && isLandscapeVideo && (
                    <>
                      <button
                        type="button"
                        onClick={() => {
                          if (zoom.scale > 1.05) {
                            setZoom({ scale: 1, x: 0, y: 0, gesturing: false });
                            setPortraitFit("contain");
                          } else {
                            setPortraitFit((f) => (f === "contain" ? "cover" : "contain"));
                          }
                        }}
                        className="hg-chip-strong px-3 h-7 rounded-full text-[11.5px] font-semibold flex items-center gap-1.5 pressable elev-1">
                        {zoom.scale > 1.05
                          ? `还原缩放 (${zoom.scale.toFixed(1)}x)`
                          : portraitFit === "contain"
                            ? "放大铺满"
                            : "完整适应"}
                      </button>
                      <button
                        type="button"
                        onClick={enterFs}
                        className="hg-chip-strong px-3 h-7 rounded-full text-[11.5px] font-semibold flex items-center gap-1 pressable elev-1">
                        <IExpand size={12} />横屏全屏
                      </button>
                    </>
                  )}
                  {(!isLandscapeVideo || preview) && zoom.scale > 1.05 && (
                    <button
                      type="button"
                      onClick={() => setZoom({ scale: 1, x: 0, y: 0, gesturing: false })}
                      className="hg-chip-strong px-3 h-7 rounded-full text-[11.5px] font-semibold flex items-center gap-1 pressable elev-1">
                      还原缩放 ({zoom.scale.toFixed(1)}x)
                    </button>
                  )}
                </div>
              )}

              {preview && !clean && <div className="cinema-hero-controls">
                <div className="cinema-hero-copy">
                  <div className="hg-preview-heading cinema-source">{onChooseSource
                    ? <GlassButton material="clear" size="sm" optics={FREETV_MEDIA_OPTICS} onClick={e => onChooseSource(e as unknown as React.MouseEvent<HTMLButtonElement>)} aria-label={`选择首页片源 · ${sourceName}`} aria-haspopup="dialog" className="!h-8 !px-3 !text-white">{sourceName}<IChevronDown size={14}/></GlassButton>
                    : sourceName || author}</div>
                  <h1><button title="作品详情" aria-label="作品详情" onClick={showDetails}>{title}</button></h1>
                  <p>{[episodeLabel && (/^\d+$/.test(episodeLabel) ? `第 ${episodeLabel} 集` : episodeLabel), episodeCount>0 && `共 ${episodeCount} 集`].filter(Boolean).join(" · ")}</p>
                  <div className="hg-preview-actions cinema-actions">
                    {mode==="feed" ? onBack && <button type="button" onClick={onBack} aria-label="返回" title="返回" className="player-control !w-10 !h-10 !px-0"><IBack size={22}/></button> : <GlassButton material="clear" size="md" blur={8} tint={0.44} pull={!motionOff} swell={!motionOff} optics={FREETV_MEDIA_OPTICS} className="cinema-play !text-white" onClick={onBeginPlayback} aria-label="播放正片" title="播放正片"><IPlayF size={22}/></GlassButton>}
                    {panels.episodes && (mode==="feed" || episodeCount!==1) && <GlassButton material="clear" size="md" optics={FREETV_MEDIA_OPTICS} className="!text-white" onClick={()=>setPanel("episodes")}>选集</GlassButton>}
                    <GlassButton material="clear" size="md" optics={FREETV_MEDIA_OPTICS} className="!px-3 !text-white" onClick={()=>setMuted(v=>!v)} aria-label={muted?"取消静音":"静音"} title={muted?"取消静音":"静音"}>{muted?<IVolMute size={19}/>:<IVol size={19}/>}</GlassButton>
                    {onFavorite && <GlassButton material="clear" size="md" optics={FREETV_MEDIA_OPTICS} className="!px-3 !text-white" onClick={onFavorite} aria-label={favorite?"取消本地收藏":"本地收藏"} aria-pressed={favorite} title={favorite?"取消本地收藏":"本地收藏"}>{favorite?<IHeartF size={19}/>:<IHeart size={19}/>}</GlassButton>}
                    {mode==="feed" && <GlassButton material="clear" size="md" optics={FREETV_MEDIA_OPTICS} className="!px-3 !text-white" onClick={()=>setPanel("more")} aria-label="更多" title="更多播放选项"><IMore size={19}/></GlassButton>}
                  </div>
                </div>
                {(mode==="feed"||onPrevious||onNext) && <div className="cinema-pager">
                  {(mode==="feed"||onPrevious) && <GlassButton material="clear" size="md" optics={FREETV_MEDIA_OPTICS} className="!text-white" disabled={!onPrevious} aria-label="上一个" title={mode==="feed"?"上一条":"上一部"} onClick={()=>go(-1)}><IBack size={18}/></GlassButton>}
                  {(mode==="feed"||onNext) && <GlassButton material="clear" size="md" optics={FREETV_MEDIA_OPTICS} className="!text-white" disabled={!onNext} aria-label="下一个" title={mode==="feed"?"下一条":"下一部"} onClick={()=>go(1)}>{mode==="feed"?"下一条":"下一部"}<IChevR size={18}/></GlassButton>}
                </div>}
                <div className="hg-preview-footer cinema-seek"><input aria-label="预览进度" type="range" min={0} max={duration||1} step=".1" data-tv-step={isTv ? 5 : undefined} disabled={!duration} value={Math.min(time,duration||1)} onPointerUp={e=>e.currentTarget.blur()} onPointerCancel={e=>e.currentTarget.blur()} onChange={e=>{videoRef.current?.seek(Number(e.target.value));setTime(Number(e.target.value));}} style={{"--progress":`${barProgress*100}%`} as React.CSSProperties}/></div>
              </div>}
              {!preview && !clean && !fs && !controlsLocked && (title || onBack) && <header className="hg-watch-heading"
                onMouseDown={e=>{if(isDesktop&&e.button===0&&!(e.target as HTMLElement).closest("button,input,select,a")){e.preventDefault();const win=getCurrentWindow();void (e.detail===2?win.toggleMaximize():win.startDragging()).catch(()=>{});}}}>
                {onBack&&<button type="button" aria-label="返回" onClick={onBack}><IBack size={22}/></button>}
                <div className="hg-watch-title"><h1>{title}</h1><p>{episodeLabel ? `${/^第/.test(episodeLabel)?episodeLabel:`第 ${episodeLabel} 集`}${episodeCount?` / 共 ${episodeCount} 集`:""}` : author}{qualityLabel ? ` · ${qualityLabel}` : ""}</p></div>
                  {!isDesktop&&!isTv&&<>
                    {media?.playback.downloadable && (
                      <button type="button" disabled={downloadController.busy} aria-label={downloadController.item?.state === "complete" ? "已离线保存" : "下载视频"} onClick={triggerDownload}>
                        {downloadController.item?.state === "complete" ? <ICheck size={21}/> : <IDownload size={21}/>}
                      </button>
                    )}
                    <button type="button" aria-label={muted?"取消静音":"静音"} onClick={()=>setMuted(v=>!v)}>{muted?<IVolMute size={23}/>:<IVol size={23}/>}</button>
                    <MediaAccelerationIconButton controller={accel} size={21} onClick={() => setPanel("acceleration")} />
                    <button type="button" aria-label="更多" onClick={()=>setPanel("more")}><IMore size={24}/></button>
                  </>}
                {isDesktop&&store.watching&&<PlaybackWindowActions/>}
              </header>}
            </section>
          );
        })}
      </div>

      {/* 桌面控制条 */}
      {!preview && (usesDesktopUi || (!fs && !clean)) && (
        <PlayerControls
          {...playbackButtons}
          time={time} duration={duration} buffered={buffered} rate={rate}
          muted={muted} volume={volume} fullscreen={fullscreen}
          visible={active && (!usesDesktopUi || !idle || paused || !!panel || accelOpen)}
          seekEnabled={active && !controlsLocked}
          seekKey={playKey}
          seekPreviewMedia={media && isDesktop && !isTv && !live ? media : undefined}
          seekPreviewReady={!waiting}
          onSeek={(t, source) => { if (usesDesktopUi) wake(); videoRef.current?.seek(t, source); setTime(t); }}
          onSeekInteraction={() => { if (usesDesktopUi) wake(); }}
          onRate={changeRate}
          onMute={() => setMuted((m) => !m)}
          onVolume={(v) => setVolume(v)}
          favorite={favorite} onFavorite={onFavorite}
          download={media?.playback.downloadable ? {
            state: downloadController.item?.state,
            percent: downloadPct,
            busy: downloadController.busy,
            onClick: triggerDownload,
          } : undefined}
          acceleration={<MediaAccelerationButton controller={accel} open={accelOpen} onOpenChange={(next) => { if (next) wake(); setAccelOpen(next); }} onOpenProxy={() => { setAccelOpen(false); setPanel("proxy"); }} isTv={isTv} />}
          onLock={lockControls}
          onFullscreen={isDesktop ? toggleFull : enterFs}
          mobile={isTouch} onMore={()=>setPanel("more")}
        />
      )}

      {usesDesktopUi ? <aside data-theme="dark" aria-labelledby={panel ? panelTitle : undefined} aria-hidden={!panel} data-tv-modal={(isTv || desktopTvMode) && panel ? true : undefined} className={`desktop-dock-panel ${panel ? "is-open" : ""}`}><div className="desktop-dock-inner">{panelContent}</div></aside> : <Sheet open={!!panel && active} theme="dark" z="z-[60]" onClose={() => setPanel(null)}><div role="dialog" aria-modal="true" aria-labelledby={panelTitle} aria-hidden={!panel} className="hg-player-sheet flex flex-col">{panelContent}</div></Sheet>}
      </div>
      {handoff.overlay}
      {hint&&<div role="status" className="absolute top-1/3 left-1/2 -translate-x-1/2 z-50 px-4 py-2 rounded-full bg-black/70 text-white text-xs pointer-events-none">{hint}</div>}
      {controlsLocked && <PlaybackLock active={active} onUnlock={() => { setControlsLocked(false); wake(); }} />}
    </div>
    </div>
  );
}
