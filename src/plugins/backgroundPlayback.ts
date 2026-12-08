export type BackgroundIdentity = { sessionId: string; version: number };

export interface BackgroundPlaybackSnapshot extends BackgroundIdentity {
  positionSec: number;
  rate: number;
  paused: boolean;
  stopped?: boolean;
  error?: string;
}

export async function matchingBackgroundSnapshot(
  result: Promise<BackgroundPlaybackSnapshot | null>,
  expected: BackgroundIdentity,
  current: () => BackgroundIdentity | null,
) {
  const snapshot = await result;
  const active = current();
  if (!snapshot || !active ||
      expected.sessionId !== active.sessionId || expected.version !== active.version ||
      snapshot.sessionId !== active.sessionId || snapshot.version !== active.version) return null;
  return snapshot;
}
let latestStamp = 0;

export function backgroundStamp(): number {
  latestStamp = Math.max(latestStamp + 1, Math.round((performance.timeOrigin + performance.now()) * 1000));
  return latestStamp;
}

