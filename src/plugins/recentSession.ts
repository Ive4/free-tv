import { onPluginAuthFailure, onPluginAuthSuccess, pluginCommand, releaseMedia, type PreparedMedia } from "./client";
import type { PlaybackSelection } from "./playbackSelection";

const MIN_REMAINING_MS = 5_000;
const MAX_TIMEOUT_MS = 0x7fff_ffff;

export interface RecentSessionTransport {
  activate: (sessionId: string, version: number) => Promise<unknown>;
  deactivate: (sessionId: string, version: number) => void;
  release: (sessionId: string) => void;
}

type Entry = {
  media: PreparedMedia;
  selection: PlaybackSelection;
  expires: number;
  timer: ReturnType<typeof setTimeout> | undefined;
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

/** Keeps exited VOD sessions parked in memory while valid so re-entry resumes without re-resolving. */
export class RecentSessions {
  private entries = new Map<string, Entry>();
  private generation = 0;

  constructor(private transport: RecentSessionTransport, private now = Date.now) {}

  private scheduleExpiry(key: string, entry: Entry): void {
    if (!Number.isFinite(entry.expires)) return;
    const remaining = entry.expires - this.now();
    if (remaining <= 0) {
      this.entries.delete(key);
      this.transport.release(entry.media.sessionId);
      return;
    }
    entry.timer = setTimeout(() => {
      if (this.entries.get(key) !== entry) return;
      entry.timer = undefined;
      if (entry.expires - this.now() > 0) {
        this.scheduleExpiry(key, entry);
        return;
      }
      this.entries.delete(key);
      this.transport.release(entry.media.sessionId);
    }, Math.min(remaining, MAX_TIMEOUT_MS));
  }

  park(key: string, media: PreparedMedia, selection: PlaybackSelection): boolean {
    if (!isParkable(media, this.now())) {
      this.transport.release(media.sessionId);
      return false;
    }
    const existing = this.entries.get(key);
    if (existing) {
      if (existing.timer !== undefined) clearTimeout(existing.timer);
      this.entries.delete(key);
      if (existing.media.sessionId !== media.sessionId) {
        this.transport.release(existing.media.sessionId);
      }
    }
    const now = this.now();
    const expiresAt = media.playback.expiresAt;
    const expires = expiresAt != null ? expiresAt - MIN_REMAINING_MS : Infinity;
    if (Number.isFinite(expires) && expires - now <= MIN_REMAINING_MS) {
      this.transport.release(media.sessionId);
      return false;
    }
    this.transport.deactivate(media.sessionId, media.version);
    const entry: Entry = {
      media,
      selection,
      expires,
      timer: undefined,
    };
    this.entries.set(key, entry);
    this.scheduleExpiry(key, entry);
    return true;
  }

  has(key: string): boolean {
    const entry = this.entries.get(key);
    if (!entry) return false;
    const now = this.now();
    const expiresAt = entry.media.playback.expiresAt;
    if (entry.expires <= now + MIN_REMAINING_MS || (expiresAt != null && expiresAt <= now + MIN_REMAINING_MS)) {
      if (entry.timer !== undefined) clearTimeout(entry.timer);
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
    if (entry.timer !== undefined) clearTimeout(entry.timer);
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
      if (entry.timer !== undefined) clearTimeout(entry.timer);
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
