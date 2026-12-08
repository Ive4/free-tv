import SubtitlesOctopus from "libass-wasm";

export function attachAss(video: HTMLVideoElement, trackUrl: string, onError: () => void) {
  const assets = new URL(`${import.meta.env.BASE_URL}ass/`, document.baseURI);
  const renderer = new SubtitlesOctopus({
    video,
    subUrl: trackUrl,
    workerUrl: new URL("subtitles-octopus-worker.js", assets).href,
    legacyWorkerUrl: new URL("subtitles-octopus-worker-legacy.js", assets).href,
    fallbackFont: new URL("NotoSansSC-Regular.woff2", assets).href,
    onError,
  });
  return { dispose: () => renderer.dispose() };
}
