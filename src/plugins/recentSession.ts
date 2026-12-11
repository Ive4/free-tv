import { onPluginAuthFailure, onPluginAuthSuccess, pluginCommand, releaseMedia, type PreparedMedia } from "./client";
import type { PlaybackSelection } from "./playbackSelection";

const MAX_PARKED = 2;
const PARK_TTL_MS = 90_000;
const MIN_REMAINING_MS = 5_000;

export interface RecentSessionTransport {
  activate: (sessionId: string, version: number) => Promise<unknown>;
  deactivate: (sessionId: string, version: number) => void;
  release: (sessionId: string) => void;
}

type Entry = {
  media: PreparedMedia;
  selection: PlaybackSelection;
  expires: number;
  timer: ReturnType<typeof setTimeout>;
};

export function recentSessionKey(
  environmentKey: string,
  pluginId: string,
  mediaId: string,
  playlistId: string | undefined,
  episodeId: string,
  serverId: string | undefined,
) {
  return JSON.stringify([environmentKey, pluginId, mediaId, playlistId ?? null, episodeId, serverId ?? null]);
}

export function isParkable(media: PreparedMedia | null | undefined, now = Date.now()): boolean {
  if (!media || media.playback.local) return false;
  const sourceStream = media.choices.source.streams.find(stream => stream.index === media.choices.source.streamIndex);
  const resolverStream = media.choices.resolver?.streams.find(stream => stream.index === media.choices.resolver!.streamIndex);
  if (sourceStream?.kind === "torrent" || sourceStream?.kind === "external"
    || resolverStream?.kind === "torrent" || resolverStream?.kind === "external") {
    return false;
  }
  const expiresAt = media.playback.expiresAt;
  if (expiresAt !== undefined && expiresAt !== null && expiresAt - now <= 10_000) {
    return false;
  }
  return true;
}

/** Keeps recently exited VOD sessions parked briefly so re-entry resumes without re-resolving. */
export class RecentSessions {
  private entries = new Map<string, Entry>();
  private generation = 0;

  constructor(private transport: RecentSessionTransport, private now = Date.now) {}

  park(key: string, media: PreparedMedia, selection: PlaybackSelection): boolean {
    if (!isParkable(media, this.now())) {
      this.transport.release(media.sessionId);
      return false;
    }
    const existing = this.entries.get(key);
    if (existing) {
      clearTimeout(existing.timer);
      this.entries.delete(key);
      if (existing.media.sessionId !== media.sessionId) {
        this.transport.release(existing.media.sessionId);
      }
    }
    const now = this.now();
    const expiresAt = media.playback.expiresAt;
    const expires = Math.min(now + PARK_TTL_MS, expiresAt != null ? expiresAt - MIN_REMAINING_MS : Infinity);
    const delay = expires - now;
    if (delay <= MIN_REMAINING_MS) {
      this.transport.release(media.sessionId);
      return false;
    }
    this.transport.deactivate(media.sessionId, media.version);
    const entry: Entry = {
      media,
      selection,
      expires,
      timer: setTimeout(() => {
        if (this.entries.get(key) === entry) {
          this.entries.delete(key);
          this.transport.release(media.sessionId);
        }
      }, delay),
    };
    this.entries.set(key, entry);
    while (this.entries.size > MAX_PARKED) {
      const oldestKey = this.entries.keys().next().value!;
      const oldest = this.entries.get(oldestKey)!;
      clearTimeout(oldest.timer);
      this.entries.delete(oldestKey);
      this.transport.release(oldest.media.sessionId);
    }
    return true;
  }

  has(key: string): boolean {
    const entry = this.entries.get(key);
    if (!entry) return false;
    const now = this.now();
    const expiresAt = entry.media.playback.expiresAt;
    if (entry.expires <= now + MIN_REMAINING_MS || (expiresAt != null && expiresAt <= now + MIN_REMAINING_MS)) {
      clearTimeout(entry.timer);
      this.entries.delete(key);
      this.transport.release(entry.media.sessionId);
      return false;
    }
    return true;
  }

  async take(key: string): Promise<{ media: PreparedMedia; selection: PlaybackSelection } | undefined> {
    const entry = this.entries.get(key);
    if (!entry) return undefined;
    this.entries.delete(key);
    clearTimeout(entry.timer);
    const now = this.now();
    const expiresAt = entry.media.playback.expiresAt;
    if (entry.expires <= now + MIN_REMAINING_MS || (expiresAt != null && expiresAt <= now + MIN_REMAINING_MS)) {
      this.transport.release(entry.media.sessionId);
      return undefined;
    }
    const epoch = this.generation;
    try {
      await this.transport.activate(entry.media.sessionId, entry.media.version);
    } catch {
      this.transport.release(entry.media.sessionId);
      return undefined;
    }
    if (epoch !== this.generation) {
      this.transport.release(entry.media.sessionId);
      return undefined;
    }
    return { media: entry.media, selection: entry.selection };
  }

  clear(): void {
    this.generation++;
    for (const entry of this.entries.values()) {
      clearTimeout(entry.timer);
      this.transport.release(entry.media.sessionId);
    }
    this.entries.clear();
  }
}

export const recentSessions = new RecentSessions({
  activate: (sessionId, version) => pluginCommand("media.activity", { sessionId, version, playing: true }),
  deactivate: (sessionId, version) => {
    void pluginCommand("media.activity", { sessionId, version, playing: false })
      .then(() => {
        if (typeof window !== "undefined") window.dispatchEvent(new Event("hpp.playback.idle"));
      })
      .catch(() => {});
  },
  release: releaseMedia,
});

if (typeof window !== "undefined") {
  const clear = () => recentSessions.clear();
  onPluginAuthSuccess(clear);
  onPluginAuthFailure(clear);
  window.addEventListener("hpp.changed", clear);
  window.addEventListener("hpp.proxy.changed", clear);
  window.addEventListener("beforeunload", clear);
}
