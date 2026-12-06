import type { Episode, MediaDetail } from "../plugins/protocol";

export type PlaybackHandoffTarget = {
  pluginId: string;
  mediaId: string;
  playlistId: string;
  episodeId: string;
  positionSec: number;
};
export type HandoffKey = { connectionId: string; requestId: number };
export type HandoffCancellation = "declined" | "cancelled" | "timedOut";
export type HandoffFailure = "busy" | "sourceMissing" | "sourceUnavailable" | "episodeUnavailable"
  | "positionUnavailable" | "loginRequired" | "resolverRequired" | "playbackFailed";
type ActivePhase = "resolving" | "confirming" | "starting";
export type ActivePlaybackHandoff = HandoffKey & { phase: ActivePhase };
export type PlaybackHandoffReceipt = { requestId: number } & (
  | { phase: ActivePhase | "playing" }
  | { phase: "cancelled"; reason: HandoffCancellation }
  | { phase: "failed"; reason: HandoffFailure }
);
export type PlaybackHandoffEvent =
  | { kind: "confirm" | "start" | "playing" }
  | { kind: "cancel"; reason: HandoffCancellation }
  | { kind: "fail"; reason: HandoffFailure };
export type HandoffStart = {
  kind: "handoff"; key: HandoffKey; target: PlaybackHandoffTarget;
  detail: MediaDetail; episode: Episode; pluginRevision: string;
};
export function sameHandoff(key: HandoffKey, other: HandoffKey | null): boolean {
  return key.connectionId === other?.connectionId && key.requestId === other.requestId;
}
