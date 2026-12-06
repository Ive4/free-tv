import type { SmartAction } from "./intent";
import type { TvAction } from "./tvActions";

type RemoteRequest = { id: number; action: Exclude<TvAction, { kind: "reviewPlugins" }> | { kind: "transferPlugins"; ids: string[] } };

export interface AppRemotePage {
  name: string;
  smartCommands: boolean;
  speechEnabled: boolean;
  request(path: string, body?: RemoteRequest, playbackId?: string, episodePage?: number): Promise<unknown>;
  listPlugins(): Promise<{ id: string; name: string; version: string }[]>;
  parseIntent(input: string): SmartAction | null;
  voice(): Promise<string | null>;
  openVoiceSettings(): void;
  readDraft(): string;
  writeDraft(value: string): void;
  onClose(message: string): void;
}

export function mountRemote(root: ParentNode, app?: AppRemotePage): {
  dispose(): void;
  setCapabilities(smartCommands: boolean, speechEnabled: boolean): void;
};
