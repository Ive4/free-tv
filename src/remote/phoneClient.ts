import { invoke } from "@tauri-apps/api/core";
import type { TvAction } from "./tvActions";
import type { PlaybackHandoffTarget } from "./playbackHandoff";

export type SavedTv = { id: string; name: string; remark: string; online: boolean; connected: boolean; lastConnected: number; needsApproval: boolean };
type Nearby = { id: string; name: string };
export type Paired = { kind: "connected"; id: string; name: string };
export type Waiting = { kind: "waiting"; name: string; comparison: string };
export type Occupied = { kind: "occupied"; name: string; takeover: string };
export type PairReply = Waiting | Paired | Occupied | { kind: "idle" | "denied" | "blocked" | "expired" };
export type Devices = { saved: SavedTv[]; nearby: Nearby[]; smart: boolean; voiceEnabled: boolean; error: string | null; pending: PairReply };
export type HandoffConnection = {
  kind: "ready"; connectionId: string; created: boolean; supported: boolean;
};
export type PhoneCommand =
  | { kind: "list"; refresh: boolean }
  | { kind: "request" | "connect"; id: string }
  | { kind: "scan"; link: string }
  | { kind: "takeover"; takeover: string }
  | { kind: "rename"; id: string; remark: string }
  | { kind: "forget"; id: string; localOnly: boolean }
  | { kind: "smart" | "voicePreference"; enabled: boolean }
  | { kind: "action"; id: number; action: TvAction }
  | { kind: "transferPlugins"; id: number; ids: string[] }
  | { kind: "state"; playback?: string; page?: number }
  | { kind: "handoffOpen"; deviceId: string }
  | { kind: "handoffStart"; connectionId: string; target: PlaybackHandoffTarget }
  | { kind: "handoffState" | "handoffCancel"; connectionId: string; requestId: number }
  | { kind: "handoffClose"; connectionId: string }
  | { kind: "handoffTransferSource"; connectionId: string; pluginId: string }
  | { kind: "pairStatus" | "cancelPair" | "loadPage" | "disconnect" | "scanCamera" | "voiceStatus" | "voiceModelDownload" | "voiceModelProgress" | "voicePrepare" | "voiceListen" | "voiceProgress" | "voiceStop" | "voiceCancel" | "voiceSettings" };

export function phoneCommand<T>(command: PhoneCommand) {
  return invoke<T>("phone_remote", { command });
}
