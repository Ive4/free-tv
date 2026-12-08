export type ExternalAudioState = "loading" | "ready" | "error";

export function synchronizeExternalAudio(
  video: HTMLVideoElement,
  audio: HTMLAudioElement,
  onState: (state: ExternalAudioState) => void,
) {
  let muted = video.muted;
  let videoWaiting = video.readyState < 3;
  let audioWaiting = audio.readyState < 3;
  let status: ExternalAudioState | undefined;
  let playAttempt = 0;
  let pending = false;
  let disposed = false;

  const report = (state: ExternalAudioState) => {
    if (status === state) return;
    status = state;
    onState(state);
  };
  const silence = () => {
    audio.muted = true;
    if (pending) {
      pending = false;
      playAttempt++;
    }
    audio.pause();
  };
  const fail = () => {
    if (disposed) return;
    silence();
    report("error");
  };
  function sync() {
    if (disposed || status === "error") return;
    if (audio.playbackRate !== video.playbackRate) audio.playbackRate = video.playbackRate;
    if (audio.readyState >= 1 && !audio.seeking && Math.abs(audio.currentTime - video.currentTime) > 0.25) {
      silence();
      audio.currentTime = video.currentTime;
    }
    if (audioWaiting || audio.seeking || audio.readyState < 3) {
      silence();
      report("loading");
      return;
    }
    if (video.paused || video.seeking || videoWaiting || video.ended || video.currentTime >= audio.duration) {
      silence();
      report("ready");
      return;
    }
    if (pending) return;
    if (audio.paused) {
      const attempt = ++playAttempt;
      pending = true;
      void audio.play().then(() => {
        if (attempt !== playAttempt || disposed) return;
        pending = false;
        sync();
      }, () => {
        if (attempt === playAttempt) fail();
      });
      return;
    }
    audio.muted = muted;
    report("ready");
  }

  const waitVideo = () => { videoWaiting = true; sync(); };
  const resumeVideo = () => { videoWaiting = video.readyState < 3; sync(); };
  const waitAudio = () => { audioWaiting = true; sync(); };
  const resumeAudio = () => { audioWaiting = false; sync(); };
  const listen = new AbortController();
  const options = { signal: listen.signal };
  for (const event of ["waiting", "seeking"]) video.addEventListener(event, waitVideo, options);
  for (const event of ["playing", "seeked"]) video.addEventListener(event, resumeVideo, options);
  for (const event of ["pause", "ended", "ratechange", "timeupdate"]) video.addEventListener(event, sync, options);
  audio.addEventListener("waiting", waitAudio, options);
  audio.addEventListener("canplay", resumeAudio, options);
  for (const event of ["loadedmetadata", "seeked", "ended"]) audio.addEventListener(event, sync, options);
  audio.addEventListener("error", fail, options);
  sync();

  return {
    setMuted(value: boolean) {
      muted = value;
      sync();
    },
    fail,
    dispose() {
      disposed = true;
      listen.abort();
      silence();
    },
  };
}
