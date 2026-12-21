import { forwardRef, useEffect, useImperativeHandle, useLayoutEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import Hls from "hls.js";
import workerPath from 'hls.js/dist/hls.worker.js?url';
import { hlsPlaybackPath } from '../plugins/mediaCapabilities';
import { playbackTiming } from '../plugins/playbackTiming';
import { pluginCommand, type PreparedMedia } from "../plugins/client";
import { synchronizeExternalAudio, type ExternalAudioState } from "../plugins/externalAudio";
import type { AudioTrack, SubtitleTrack } from "../plugins/protocol";
import { backgroundStamp, matchingBackgroundSnapshot, type BackgroundPlaybackSnapshot } from "../plugins/backgroundPlayback";

type PlayerEvent = "playing" | "decodeFailed" | "networkFailed" | "unsupported" | "failed";

function reportPlayerEvent(media: PreparedMedia, event: PlayerEvent) {
  void pluginCommand("media.diagnosis.event", { sessionId: media.sessionId, version: media.version, event }).catch(() => {});
}

export interface VideoHandle {
  el: () => HTMLVideoElement | null;
  play: () => void; pause: () => void; toggle: () => void;
  seek: (time: number, source?: string) => void;
  rate: (rate: number) => void; mute: (muted: boolean) => void; volume: (volume: number) => void;
}
export type InitialHandoff = {
  positionSec: number;
  onResult: (result: "playing" | "positionUnavailable") => void;
};
interface Props {
  initialHandoff?: InitialHandoff;
  subtitle: SubtitleTrack | null;
  onSubtitleError: () => void;
  audioTrack: AudioTrack | null;
  onAudioState: (state: ExternalAudioState) => void;
  backgroundPlayback?: boolean;
  backgroundTitle?: string;
  onBackgroundError?: () => void;
  media: PreparedMedia; position: number; active: boolean; autoPlay?: boolean;
  poster?: string; muted: boolean; volume: number; rate: number; fit: "contain" | "cover";
  scale: number; panX: number; panY: number; isGesturing: boolean;
  onClick: () => void; onTime: (t: number) => void; onDuration: (d: number) => void;
  onSize: (w: number,h: number) => void; onBuffered: (fraction: number) => void;
  onBuffer?: (seconds: number) => void;
  onPlaying: () => void; onPause: () => void; onWaiting: () => void;
  onEnded?: () => void; onError: () => void;
}

/** Same surface/handle as the original player, loading only host-prepared media URLs. */
export default forwardRef<VideoHandle, Props>(function VideoSurface(props, forwarded) {
  const ref=useRef<HTMLVideoElement>(null), latest=useRef(props), hls=useRef<Hls|null>(null);
  const externalAudio = useRef<{ element: HTMLAudioElement; setMuted: (muted: boolean) => void } | null>(null);
  const restageBackground = useRef<(() => void) | null>(null);
  const waitingForHandoffSeek = useRef(!!props.initialHandoff);
  const playAttempt=useRef(0), wantsPlay=useRef(props.autoPlay!==false);
  latest.current=props;
  const play=()=>{
    const v=ref.current;
    if(!v || !latest.current.active || document.hidden || waitingForHandoffSeek.current)return;
    wantsPlay.current=true;
    const attempt=++playAttempt.current, sessionId=latest.current.media.sessionId;
    if(v.paused || v.readyState<3)latest.current.onWaiting();
    void v.play().catch((error:unknown)=>{
      if(attempt!==playAttempt.current || sessionId!==latest.current.media.sessionId || !latest.current.active || document.hidden)return;
      const name=(error as {name?:string})?.name;
      if(name==='AbortError')return; // Source changes and pause interrupt pending play promises.
      if(name==='NotAllowedError'){wantsPlay.current=false;latest.current.onPause();}
      else {
        reportPlayerEvent(latest.current.media, name === "NotSupportedError" ? "unsupported" : "failed");
        latest.current.onError();
      }
    });
  };
  const pause=()=>{wantsPlay.current=false;playAttempt.current++;const v=ref.current;if(!v)return;const alreadyPaused=v.paused;v.pause();if(alreadyPaused)latest.current.onPause();};
  const mute = (muted: boolean) => {
    if (externalAudio.current) externalAudio.current.setMuted(muted);
    else if (ref.current) ref.current.muted = muted;
  };
  const volume = (value: number) => {
    if (ref.current) ref.current.volume = value;
    if (externalAudio.current) externalAudio.current.element.volume = value;
  };
  useImperativeHandle(forwarded,()=>({
    el:()=>ref.current, play, pause,
    toggle:()=>{const v=ref.current;if(v?.paused)play();else pause();},
    seek:(t)=>{const v=ref.current;if(!v || !Number.isFinite(t) || !Number.isFinite(v.duration))return;const target=Math.max(0,Math.min(v.duration-.15,t));hls.current?.startLoad(target);v.currentTime=target;latest.current.onTime(target);},
    rate:r=>{if(ref.current)ref.current.playbackRate=r;},mute,volume,
  }),[]);
  useEffect(()=>{
    const v=ref.current!;let disposed=false,failed=false,resume=false;
    playAttempt.current++;wantsPlay.current=latest.current.autoPlay!==false;
    const started=performance.now(); let firstFrame: number | undefined;
    const p=latest.current;
    const identity = { sessionId: p.media.sessionId, version: p.media.version };
    let armed = false, lastStage = 0;
    const enabled = () => latest.current.backgroundPlayback && !latest.current.audioTrack && latest.current.active;
    const nativeFinish = () => invoke<BackgroundPlaybackSnapshot | null>("background_playback_finish", {
      ...identity, stamp: backgroundStamp(),
    });
    const stopNative = () => {
      if (!armed) return;
      armed = false;
      void nativeFinish().catch(() => {});
    };
    const stageNative = (activate: boolean) => {
      if (!enabled() || v.readyState < 1 || waitingForHandoffSeek.current) return;
      armed = true;
      const current = latest.current;
      void invoke("background_playback_start", {
        input: {
          ...identity, sourceId: p.media.providerId, positionSec: v.currentTime, rate: v.playbackRate,
          paused: v.paused, volume: v.muted ? 0 : v.volume, activate, title: current.backgroundTitle,
          stamp: backgroundStamp(),
        },
      }).catch(() => { if (!disposed && activate) current.onBackgroundError?.(); });
    };
    const restage = () => {
      if (!enabled()) stopNative();
      else if (!document.hidden && (!v.paused || armed)) stageNative(false);
    };
    restageBackground.current = restage;
    let ended=false, previousTime=v.currentTime;
    const finish=()=>{if(!disposed&&!ended){ended=true;stopNative();latest.current.onEnded?.();}};
    const timeUpdate=()=>{
      const time=v.currentTime, advanced=time>previousTime+.01;
      if(time<previousTime-.5)ended=false;
      previousTime=time;
      const stamp = performance.now();
      if (!ended && !document.hidden && !v.paused && stamp - lastStage >= 700) {
        lastStage = stamp;
        stageNative(false);
      }
      if(advanced&&wantsPlay.current&&latest.current.active&&!document.hidden&&!v.seeking&&Number.isFinite(v.duration)&&v.duration>0&&time>=v.duration-.3)finish();
    };
    const activity=(playing:boolean)=>void pluginCommand("media.activity",{sessionId:p.media.sessionId,version:p.media.version,playing}).then(()=>{if(!playing)window.dispatchEvent(new Event("hpp.playback.idle"));}).catch(()=>{});
    const fail = (event?: PlayerEvent) => {
      if (disposed || failed) return;
      failed = true;
      stopNative();
      if (event) reportPlayerEvent(p.media, event);
      latest.current.onError();
    };
    const mediaError = () => {
      const code = v.error?.code;
      if (code === MediaError.MEDIA_ERR_ABORTED) return;
      fail(code === MediaError.MEDIA_ERR_DECODE ? "decodeFailed"
        : code === MediaError.MEDIA_ERR_NETWORK ? "networkFailed"
        : code === MediaError.MEDIA_ERR_SRC_NOT_SUPPORTED ? "unsupported" : "failed");
    };
    const handoff = p.initialHandoff;
    let seekStarted = false, handoffReported = false;
    waitingForHandoffSeek.current = !!handoff;
    const locateHandoff = () => {
      if (!handoff || seekStarted || handoffReported || v.readyState < 1) return;
      const time = handoff.positionSec;
      const seekable = v.seekable;
      if (Number.isFinite(v.duration) && time >= v.duration) {
        handoffReported = true;
        handoff.onResult("positionUnavailable");
        return;
      }
      if (!Array.from({ length: seekable.length }, (_, index) => index)
          .some(index => time >= seekable.start(index) && time <= seekable.end(index))) {
        if (v.readyState >= 3 && seekable.length > 0) {
          handoffReported = true;
          handoff.onResult("positionUnavailable");
        }
        return;
      }
      seekStarted = true;
      if (time === 0 && v.currentTime === 0 && !v.seeking) {
        waitingForHandoffSeek.current = false;
        if (wantsPlay.current) play();
        return;
      }
      hls.current?.startLoad(time);
      v.currentTime = time;
    };
    const metadata = () => {
      if (handoff) { locateHandoff(); return; }
      if (p.position > 0 && Number.isFinite(v.duration)) {
        v.currentTime = Math.min(p.position, Math.max(0, v.duration - .15));
        previousTime = v.currentTime;
      }
      if (latest.current.active && wantsPlay.current) play();
    };
    const seeked = () => {
      previousTime = v.currentTime;
      if (handoff && seekStarted && waitingForHandoffSeek.current) {
        if (Math.abs(v.currentTime - handoff.positionSec) > .15) {
          handoffReported = true;
          handoff.onResult("positionUnavailable");
          return;
        }
        waitingForHandoffSeek.current = false;
        if (wantsPlay.current) play();
      }
    };
    let reportedPlaying = false;
    const playing = () => {
      if (disposed || waitingForHandoffSeek.current) return;
      if (handoff && !handoffReported) {
        handoffReported = true;
        handoff.onResult("playing");
      }
      activity(true);
      if (!reportedPlaying) {
        reportedPlaying = true;
        reportPlayerEvent(p.media, "playing");
      }
      if (!document.hidden) stageNative(false);
      latest.current.onPlaying();
    };
    const paused=()=>{
      if (!disposed && v.paused) {
        activity(false);
        if (armed && !document.hidden) stageNative(false);
        latest.current.onTime(v.currentTime);
        if (!v.ended) {
          if(wantsPlay.current&&latest.current.active&&v.readyState<3) latest.current.onWaiting();
          else latest.current.onPause();
        }
      }
    };
    const visibility = async () => {
      if (document.hidden) {
        resume = !v.paused;
        if (resume) stageNative(true);
        v.pause();
        hls.current?.stopLoad();
        return;
      }
      let shouldPlay = resume;
      resume = false;
      if (armed) {
        armed = false;
        try {
          const snapshot = await matchingBackgroundSnapshot(nativeFinish(), identity, () => {
            if (disposed || document.hidden || !latest.current.active) return null;
            return latest.current.media;
          });
          if (snapshot) {
            if (Number.isFinite(snapshot.positionSec) && snapshot.positionSec >= 0) {
              v.currentTime = Number.isFinite(v.duration)
                ? Math.min(snapshot.positionSec, Math.max(0, v.duration - 0.15))
                : snapshot.positionSec;
              latest.current.onTime(v.currentTime);
            }
            v.playbackRate = snapshot.rate;
            shouldPlay = !snapshot.paused && !snapshot.stopped && !snapshot.error;
            if (snapshot.error) latest.current.onBackgroundError?.();
          }
        } catch {
          if (!disposed) latest.current.onBackgroundError?.();
        }
      }
      if (!disposed && !document.hidden && latest.current.active && shouldPlay) {
        hls.current?.startLoad(v.currentTime);
        play();
      }
    };
    v.muted=p.muted;v.volume=p.volume;v.playbackRate=p.rate;
    v.addEventListener("loadedmetadata",metadata);v.addEventListener("canplay",locateHandoff);v.addEventListener("progress",locateHandoff);v.addEventListener("error",mediaError);v.addEventListener("playing",playing);v.addEventListener("pause",paused);v.addEventListener("ended",finish);v.addEventListener("timeupdate",timeUpdate);v.addEventListener("seeked",seeked);document.addEventListener("visibilitychange",visibility);
    let destroyDash: (() => void) | undefined;
    if (p.media.format === "dash") {
      void import("../plugins/dashPlayback").then(({ attachDash }) => {
        if (!disposed) destroyDash = attachDash(v, p.media.url, () => fail("failed"));
      }).catch(() => fail("failed"));
    } else if(p.media.format==="hls"&&hlsPlaybackPath(v)==="mse"){
      const engine=new Hls({enableWorker:true,workerPath,autoStartLoad:p.active&&!document.hidden,startPosition:Math.max(0,p.position),backBufferLength:30,startFragPrefetch:true,maxBufferLength:30,maxMaxBufferLength:90,fragLoadingMaxRetry:4,fragLoadingRetryDelay:500,interstitialsController:undefined,contentSteeringController:undefined,enableInterstitialPlayback:false});
      hls.current=engine;engine.loadSource(p.media.url);engine.attachMedia(v);
      engine.on(Hls.Events.ERROR,(_,data)=>{
        if (data.fatal) fail(data.type === Hls.ErrorTypes.NETWORK_ERROR ? "networkFailed" : "failed");
      });
    }else v.src=p.media.url;
    playbackTiming(p.media.sessionId,'media-load');
    if(v.requestVideoFrameCallback)firstFrame=v.requestVideoFrameCallback(()=>{if(!disposed){playbackTiming(p.media.sessionId,'first-frame',started);if(p.media.requestedAt!==undefined)playbackTiming(p.media.sessionId,'intent-to-first-frame',p.media.requestedAt);}});
    const expiry=p.media.playback.expiresAt;
    const timer=expiry?window.setTimeout(fail,Math.max(1000,Math.min(2_147_483_647,expiry-Date.now()-5000))):undefined;
    return()=>{disposed=true;stopNative();restageBackground.current=null;playAttempt.current++;if(firstFrame!==undefined)v.cancelVideoFrameCallback(firstFrame);clearTimeout(timer);activity(false);document.removeEventListener("visibilitychange",visibility);v.removeEventListener("loadedmetadata",metadata);v.removeEventListener("canplay",locateHandoff);v.removeEventListener("progress",locateHandoff);v.removeEventListener("error",mediaError);v.removeEventListener("playing",playing);v.removeEventListener("pause",paused);v.removeEventListener("ended",finish);v.removeEventListener("timeupdate",timeUpdate);v.removeEventListener("seeked",seeked);hls.current?.destroy();hls.current=null;destroyDash?.();v.pause();v.removeAttribute("src");v.load();};
  },[props.media.sessionId,props.media.version]);
  useEffect(()=>{
    mute(props.muted);
    volume(props.volume);
    if (ref.current) ref.current.playbackRate = props.rate;
  },[props.muted,props.volume,props.rate]);
  useEffect(()=>{if(!props.active||document.hidden){ref.current?.pause();hls.current?.stopLoad();}else if(hls.current)hls.current.startLoad(ref.current?.currentTime||props.position);},[props.active,props.media.sessionId,props.media.version]);
  useEffect(() => { restageBackground.current?.(); }, [props.backgroundPlayback, props.audioTrack?.url, props.active, props.rate, props.muted, props.volume]);
  useLayoutEffect(() => {
    const video = ref.current!;
    for (const element of video.querySelectorAll("track")) {
      element.track.mode = element.getAttribute("src") === props.subtitle?.url ? "showing" : "disabled";
    }
    if (props.subtitle?.format !== "ass") return;
    const url = props.subtitle.url;
    let disposed = false;
    let attachment: { dispose: () => void } | undefined;
    const failed = () => { if (!disposed) latest.current.onSubtitleError(); };
    void import("../plugins/assSubtitles").then(({ attachAss }) => {
      if (!disposed) attachment = attachAss(video, url, failed);
    }).catch(failed);
    return () => {
      disposed = true;
      attachment?.dispose();
    };
  }, [props.subtitle?.url, props.subtitle?.format, props.media.sessionId, props.media.version]);
  useEffect(() => {
    const track = props.audioTrack;
    if (!track) return;
    const video = ref.current!;
    const audio = new Audio();
    audio.crossOrigin = "anonymous";
    audio.preload = "auto";
    audio.volume = latest.current.volume;
    const sync = synchronizeExternalAudio(video, audio, state => {
      if (latest.current.audioTrack?.url === track.url) latest.current.onAudioState(state);
    });
    sync.setMuted(latest.current.muted);
    externalAudio.current = { element: audio, setMuted: sync.setMuted };
    video.muted = true;
    let engine: Hls | undefined;
    if (track.format === "hls" && hlsPlaybackPath(video) === "mse") {
      engine = new Hls({
        enableWorker: true, workerPath, backBufferLength: 30,
        interstitialsController: undefined, contentSteeringController: undefined, enableInterstitialPlayback: false,
      });
      engine.on(Hls.Events.ERROR, (_, data) => { if (data.fatal) sync.fail(); });
      engine.loadSource(track.url);
      engine.attachMedia(audio);
    } else audio.src = track.url;
    return () => {
      sync.dispose();
      engine?.destroy();
      audio.removeAttribute("src");
      audio.load();
      externalAudio.current = null;
      video.muted = latest.current.muted;
    };
  }, [props.audioTrack?.url, props.audioTrack?.format, props.media.sessionId, props.media.version]);
  const dimensions=()=>{const v=ref.current!;if(Number.isFinite(v.duration))latest.current.onDuration(v.duration);if(v.videoWidth)latest.current.onSize(v.videoWidth,v.videoHeight);};
  const buffered=(v:HTMLVideoElement)=>{props.onBuffered(v.duration&&v.buffered.length?v.buffered.end(v.buffered.length-1)/v.duration:0);let ahead=0;for(let i=0;i<v.buffered.length;i++)if(v.buffered.start(i)<=v.currentTime+.1&&v.buffered.end(i)>v.currentTime)ahead=v.buffered.end(i)-v.currentTime;props.onBuffer?.(ahead);};
  return <div className="absolute inset-0 overflow-hidden" onClick={props.onClick}>
    <video ref={ref} playsInline disablePictureInPicture preload="auto" autoPlay={props.autoPlay && props.active && !props.initialHandoff} crossOrigin="anonymous" poster={props.poster} className="w-full h-full"
      style={{objectFit:props.fit,transform:`translate(${props.panX}px, ${props.panY}px) scale(${props.scale})`,transition:props.isGesturing?"none":"transform .18s ease"}}
      onLoadedMetadata={dimensions} onLoadedData={dimensions} onTimeUpdate={e=>{props.onTime(e.currentTarget.currentTime);buffered(e.currentTarget);}}
      onProgress={e=>buffered(e.currentTarget)}
      onPlay={()=>{if(!ref.current?.paused){wantsPlay.current=true;props.onWaiting();}}}
      onWaiting={()=>{if(!ref.current?.paused)props.onWaiting();}} onSeeking={()=>{if(!ref.current?.paused)props.onWaiting();}} onSeeked={()=>{const v=ref.current;if(v&&!props.initialHandoff&&!v.paused&&v.readyState>=3)props.onPlaying();}}>
      {props.media.playback.subtitles?.filter(t=>t.format==="vtt").map((t,i)=><track key={t.url} kind="subtitles" src={t.url} label={t.label||t.language||`字幕 ${i+1}`} srcLang={t.language}/>)}
    </video>
  </div>;
});
