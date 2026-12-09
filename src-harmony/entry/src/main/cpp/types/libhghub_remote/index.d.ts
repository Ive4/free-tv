import { resourceManager } from '@kit.LocalizationKit';

export const execute: (request: string) => Promise<string>;
export const prepareProxyImport: (request: string) => Promise<string>;
export interface SpeechProgress {
  text: string;
  endpoint: boolean;
}
export const openSpeechModel: (resources: resourceManager.ResourceManager, modelPath: string) => Object;
export const openSpeechStream: () => Object;
export const transcribe: (model: Object, stream: Object | undefined, pcm: ArrayBuffer, finished: boolean) => Promise<SpeechProgress>;
