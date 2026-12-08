declare module "libass-wasm" {
  export default class SubtitlesOctopus {
    constructor(options: {
      video: HTMLVideoElement;
      subUrl: string;
      workerUrl: string;
      legacyWorkerUrl: string;
      fallbackFont: string;
      onError?: () => void;
    });
    dispose(): void;
  }
}
