import type { Episode, MediaDetail, MediaItem, Page } from "./protocol";
import { normalizedTitle } from "./searchModel";

export interface SourceCandidate { pluginId: string; item: MediaItem }
export interface SourceEpisode { playlistId: string; episode: Episode }
export interface SourceStart {
  playlistId?: string;
  episodeId: string;
  positionSec?: number;
  restart?: boolean;
  resume?: boolean;
  linkedAttempts?: string[];
}
export interface LinkedSourceChoice { candidate: SourceCandidate; detail: MediaDetail }

export function metadataCompatible(a: MediaItem, b: MediaItem) {
  return (a.year === undefined || b.year === undefined || a.year === b.year)
    && (!a.type || !b.type || a.type === b.type);
}
export function sourceScore(reference: MediaItem, candidate: MediaItem) {
  const a = normalizedTitle(reference.title), b = normalizedTitle(candidate.title);
  if (!a || !b) return 0;
  const exact = a === b, compatible = metadataCompatible(reference, candidate);
  const grams = (value: string) => new Set(Array.from(value).map((c, i, chars) => c + (chars[i + 1] || "")));
  const left = grams(a), right = grams(b), common = [...left].filter(x => right.has(x)).length;
  const similarity = 2 * common / (left.size + right.size);
  return (exact && compatible ? 1000 : exact ? 500 : similarity * 100)
    + (compatible ? 10 : 0);
}
export function sourceEpisodes(detail: MediaDetail): SourceEpisode[] {
  return detail.playlists.flatMap(p => p.episodes.map(episode => ({ playlistId: p.id, episode })));
}
/** Incomplete pages cannot prove uniqueness across playlists. Index is never an identity. */
export function matchedSourceEpisode(previous: Episode | undefined, detail: MediaDetail): SourceEpisode | undefined {
  if (previous?.episodeNumber === undefined || detail.playlists.some(p => p.next)) return;
  const matches = sourceEpisodes(detail).filter(({ episode }) => episode.episodeNumber === previous.episodeNumber && episode.season === previous.season);
  return matches.length === 1 ? matches[0] : undefined;
}

export async function findLinkedResumeCandidates({
  current, linked, positionSec, signal, readDetail, readPage,
}: {
  current: Episode;
  linked: SourceCandidate[];
  positionSec: number;
  signal: AbortSignal;
  readDetail: (candidate: SourceCandidate) => Promise<MediaDetail>;
  readPage: (candidate: SourceCandidate, playlistId: string, cursor: string) => Promise<Page<Episode>>;
}): Promise<
  | { kind: "resume"; candidate: SourceCandidate; start: SourceStart }
  | { kind: "choose"; choice: LinkedSourceChoice }
  | { kind: "none" }
> {
  let choice: LinkedSourceChoice | undefined;
  for (const candidate of linked) {
    if (signal.aborted) break;
    try {
      const found = await readDetail(candidate);
      const playlists: MediaDetail["playlists"] = [];
      for (const list of found.playlists) {
        const episodes = new Map(list.episodes.map(episode => [episode.id, episode]));
        const cursors = new Set<string>();
        let next = list.next;
        while (next && !signal.aborted && !cursors.has(next) && cursors.size < 50 && episodes.size < 5000) {
          cursors.add(next);
          const page = await readPage(candidate, list.id, next);
          for (const episode of page.items) episodes.set(episode.id, episode);
          next = page.next;
        }
        playlists.push({ ...list, next, episodes: [...episodes.values()] });
      }
      if (signal.aborted) break;
      const detail = { ...found, playlists };
      const matched = matchedSourceEpisode(current, detail);
      if (matched && !matched.episode.locked) {
        return {
          kind: "resume", candidate,
          start: { playlistId: matched.playlistId, episodeId: matched.episode.id, positionSec },
        };
      }
      choice ??= { candidate, detail };
    } catch (error) {
      if (signal.aborted || (error as { code?: string })?.code === "CANCELLED") break;
      // A linked source can be offline or no longer allow access.
    }
  }
  return !signal.aborted && choice ? { kind: "choose", choice } : { kind: "none" };
}
