import { registerTvViewing, remotePlayback } from "../remote/tvActions";
import type { HandoffFailure, HandoffKey, HandoffStart, PlaybackHandoffEvent } from "../remote/playbackHandoff";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useHost, libraryKey, type LibraryEntry, type LocalProgress } from "./HostContext";
import { cancelTorrentSelection, pluginCommand, pluginError, releaseMedia, onPluginAuthSuccess, onPluginAuthFailure, type DownloadItem, type InstalledPlugin, type PreparedMedia, type PlaybackChoices } from "./client";
import { NextEpisode } from './nextEpisode';
import { playbackTiming } from './playbackTiming';
import { recentSessionKey, recentSessions } from './recentSession';
import TorrentFiles from "./TorrentFiles";
import { initialPlaybackSelection, rememberPlaybackSelection, type PlaybackSelection } from "./playbackSelection";
import { usePluginRequests } from "./usePluginRequests";
import PluginPlayer from "./PluginPlayer";
import type { FeedPresentation } from "../components/Feed";
import { usePreparedAssets } from "./MediaCards";
import CoverImage from "../components/CoverImage";
import type { Episode, MediaDetail, MediaItem, Page } from "./protocol";
import { Notice } from "./BrowsePages";
import CommentsPanel from "./CommentsPanel";
import MediaInteractions from "./MediaInteractions";
import { pluginProgressReporter } from "./progressReporter";
import SourceSwitcher from "./SourceSwitcher";
import { findLinkedResumeCandidates, type LinkedSourceChoice, type SourceStart } from "./sourceMatching";
import ResolverChooser from "./ResolverChooser";
import ExternalPlayback from './ExternalPlayback';
import { useStore } from "../store";
import { registerBackHandler } from "../back";
import { setMobileOrientation } from "../orientation";
import { isAndroidTv, isMobile } from "../environment";
import MediaDetailSheet from "./MediaDetailSheet";
import { IActivity, ICheck, IDownload } from "../icons";
import { Button, GlassNativeSelect, SegmentedControl } from "../components/ui";
import LoadingStatus, { InlineLoading } from "../components/LoadingStatus";
import { GlassAccordion, GlassAccordionContent, GlassAccordionItem, GlassAccordionTrigger } from "../components/liquid-glass/glass-accordion";
import { GlassButton } from "../components/liquid-glass/glass-button";
import { contentSnapshot, metadataCacheGeneration, peekMetadata, storeMetadata } from './metadataCache';
import { syncTracking, trackingPlaylist } from "./tracking";
import { inferTypeAndSubTagFromLabel } from "./categoryTaxonomy";
import { detailCategoryChips, type DetailCategoryChip } from "./detailCategory";

/** Treat near-end saved progress as finished so replaying does not immediately trigger onEnded. */
function resumablePosition(saved: LocalProgress | null | undefined): number | undefined {
  if (!saved) return undefined;
  if (saved.durationSec && Number.isFinite(saved.durationSec) && saved.durationSec > 1 && saved.positionSec >= saved.durationSec - 0.5) {
    return 0;
  }
  return saved.positionSec;
}

/** Only explicit season/episode identities can suggest alignment. Never infer from index. */
export function alignedEpisode(previous: Episode, episodes: Episode[]) {
  if (previous.episodeNumber === undefined) return undefined;
  const matches = episodes.filter(e => e.episodeNumber === previous.episodeNumber && e.season === previous.season);
  return matches.length === 1 ? matches[0] : undefined;
}
export default function PluginMediaDetail({ plugin, mediaId, onBack, manage, active = true, start, reportHandoff, onSwitch, presentation = {}, entryEpisodeId, entryItem }: {
  plugin: InstalledPlugin; mediaId: string; onBack?: () => void; manage: () => void; active?: boolean; presentation?: FeedPresentation; entryEpisodeId?: string; entryItem?: MediaItem;
  start?: SourceStart | HandoffStart; reportHandoff?: (key: HandoffKey, event: PlaybackHandoffEvent, keepView?: boolean) => void; onSwitch: (pluginId: string, mediaId: string, start?: SourceStart) => void;
}) {
  const app = useStore();
  const handoff = start && "kind" in start ? start : undefined;
  const sourceStart = start && !("kind" in start) ? start : undefined;
  const handoffOutcome = useRef<"pending" | "playing" | "failed" | "manual">("pending");
  const [suspendedForHandoff, setSuspendedForHandoff] = useState(false);
  function failHandoff(reason: HandoffFailure) {
    if (!handoff || handoffOutcome.current !== "pending") return;
    handoffOutcome.current = "failed";
    reportHandoff?.(handoff.key, { kind: "fail", reason });
  }
  const viewActive = useRef(active); viewActive.current = active;
  const host = useHost(), request = usePluginRequests(), metadataRequest = usePluginRequests();
  const linkedRequest = usePluginRequests();
  const linkedSearch = useRef<AbortController | null>(null);
  const linkedAttempts = useRef(new Set(sourceStart?.linkedAttempts));
  const [linkedChoice, setLinkedChoice] = useState<LinkedSourceChoice>();
  const cancelLinkedSearch = () => {
    linkedSearch.current?.abort();
    linkedSearch.current = null;
    linkedRequest.cancelAll();
  };
  useEffect(() => () => linkedSearch.current?.abort(), []);
  const [detailState, setDetailState] = useState<{ detail: MediaDetail; cacheGeneration: number | null; stale?: boolean } | null>(() => {
    if (handoff) return { detail: handoff.detail, cacheGeneration: null };
    const detail = peekMetadata<MediaDetail>(plugin, 'media.getDetail', { id: mediaId });
    return detail ? { detail, cacheGeneration: metadataCacheGeneration() } : null;
  });
  const detail = detailState?.detail ?? null;
  const [error, setError] = useState("");
  const [diagnosisId, setDiagnosisId] = useState<string>();
  const mergeDetail = (cacheGeneration: number, merge: (detail: MediaDetail) => MediaDetail) => {
    setDetailState(current => current && {
      detail: merge(current.detail),
      cacheGeneration: current.cacheGeneration === cacheGeneration ? cacheGeneration : null,
    });
  };
  const [snapshot, setSnapshot] = useState<MediaDetail | null>(null);
  const previewing = presentation.mode === "preview" || presentation.mode === "feed";
  const [playIntent, setPlayIntent] = useState(0);
  const [fullPlayback, setFullPlayback] = useState(!!start);
  const [detailOpen, setDetailOpen] = useState(!previewing && !start);
  const [detailRound, setDetailRound] = useState(0);
  const [needsDetail, setNeedsDetail] = useState(handoff ? false : sourceStart ? sourceStart.playlistId !== undefined : !entryEpisodeId || !previewing);
  const [episodePage, setEpisodePage] = useState(0);
  const [downloadMode, setDownloadMode] = useState(false);
  const [episodeDownloads, setEpisodeDownloads] = useState<Record<string, DownloadItem>>({});
  const [downloadBatchBusy, setDownloadBatchBusy] = useState(false);
  const manualEpisodePage = useRef(false);
  const hasActiveEpisodeDownload = Object.values(episodeDownloads).some(
    item => item.state === "queued" || item.state === "running",
  );
  const reloadEpisodeDownloads = useCallback(async () => {
    try {
      const list = await pluginCommand<DownloadItem[]>("download.list");
      const prefix = `${plugin.meta.id}:${mediaId}:`;
      const next: Record<string, DownloadItem> = {};
      for (const item of list) {
        if (item.mediaKey && item.mediaKey.startsWith(prefix)) {
          next[item.mediaKey] = item;
        }
      }
      setEpisodeDownloads(next);
    } catch {
      /* ignore transient download list read errors */
    }
  }, [plugin.meta.id, mediaId]);
  useEffect(() => {
    if (!active || (!detailOpen && !downloadMode)) return;
    void reloadEpisodeDownloads();
    if (!downloadMode && !hasActiveEpisodeDownload) return;
    const timer = window.setInterval(() => void reloadEpisodeDownloads(), 1200);
    return () => window.clearInterval(timer);
  }, [active, detailOpen, downloadMode, hasActiveEpisodeDownload, reloadEpisodeDownloads]);
  const episodeKeyFor = (epId: string, listId = playlist || "") => `${plugin.meta.id}:${mediaId}:${listId}:${epId}`;
  const queueEpisodeDownload = async (ep: Episode, listId = playlist || undefined) => {
    try {
      const item = await pluginCommand<DownloadItem>("download.add_episode", {
        pluginId: plugin.meta.id,
        mediaId,
        playlistId: listId,
        episodeId: ep.id,
        title: displayedItem?.title || mediaId,
        episodeLabel: ep.label || String(ep.episodeNumber ?? ep.index),
      });
      setEpisodeDownloads(prev => ({
        ...prev,
        [item.mediaKey || episodeKeyFor(ep.id, listId || "")]: item,
      }));
    } catch (cause) {
      setError(pluginError(cause));
    }
  };
  const queuePageDownloads = async (episodes: Episode[]) => {
    setDownloadBatchBusy(true);
    try {
      for (const ep of episodes) {
        if (ep.locked) continue;
        const existing = episodeDownloads[episodeKeyFor(ep.id)];
        if (existing && existing.state !== "failed") continue;
        await queueEpisodeDownload(ep);
      }
    } finally {
      setDownloadBatchBusy(false);
    }
  };
  const remoteAutoNext = useRef<boolean | undefined>(undefined);
  const playbackRequested = previewing || fullPlayback;
  const pendingTorrent = useRef<string | null>(null);
  const discardTorrent = () => {
    if (pendingTorrent.current) cancelTorrentSelection(pendingTorrent.current);
    pendingTorrent.current = null;
  };
  const leavePlayback = () => {
    cancelLinkedSearch();
    discardTorrent();
    if (handoff && handoffOutcome.current === "pending") {
      handoffOutcome.current = "failed";
      reportHandoff?.(handoff.key, { kind: "cancel", reason: "cancelled" });
    }
    if (document.fullscreenElement) void document.exitFullscreen().catch(() => {});
    if (isMobile && !isAndroidTv) void setMobileOrientation(false).catch(() => {});
    remoteAutoNext.current = undefined;
    setDetailOpen(false); setFullPlayback(false); app.setFs(false); app.setClean(false); app.setTheater(false);
    if (!previewing) onBack?.();
  };
  const leaveRef = useRef(leavePlayback); leaveRef.current = leavePlayback;
  useEffect(() => { if (!fullPlayback || !active) return; app.setWatching(true); return () => app.setWatching(false); }, [fullPlayback, active]);
  useEffect(() => { if (!fullPlayback || !active) return; return registerBackHandler(() => {
    if (document.querySelector(".desktop-dock-panel.is-open")) return false;
    leaveRef.current(); return true;
  }); }, [fullPlayback, active]);
  const openDetail = () => { setNeedsDetail(true); setDetailOpen(true); };
  const [playlist, setPlaylist] = useState(""), [episode, setEpisode] = useState<Episode | null>(null);
  const [media, setMedia] = useState<PreparedMedia | null>(null), [busy, setBusy] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false), [locatingEpisode, setLocatingEpisode] = useState(false);
  const [trackingBusy, setTrackingBusy] = useState(false);
  const [choices, setChoices] = useState<PreparedMedia["choices"] | null>(null);
  const [switching, setSwitching] = useState(false), startedFromSource = useRef(false);
  const openSourceSwitcher = () => {
    cancelLinkedSearch();
    setLinkedChoice(undefined);
    setSwitching(true);
  };
  const selection = useRef(initialPlaybackSelection(plugin.meta.id));
  const attempted = useRef(new Set<string>());
  const sequence = useRef(0), position = useRef(0), refreshed = useRef(false), current = useRef<{ ep: Episode; playlistId?: string } | null>(null);
  const entry = host.library.find(e => libraryKey(e.pluginId, e.mediaId) === libraryKey(plugin.meta.id, mediaId));
  const item = detail || entryItem || entry?.item || null;
  const detailRef = useRef<MediaItem | null>(item), latestHost = useRef(host); detailRef.current = item; latestHost.current = host;
  const session = useRef<PreparedMedia | null>(null), lastSave = useRef(0);
  const awaitingLinkedPlayback = useRef(!!sourceStart?.linkedAttempts);
  const failedWhileHidden = useRef(false);
  const transitioning = useRef(false), bufferAhead = useRef(0), playing = useRef(false);
  const durationRef = useRef(0), pagePending = useRef('');
  const prefetch = useMemo(() => new NextEpisode({
    prepare: (params, requestId) => pluginCommand<PreparedMedia>('media.prepare', { ...params, requestId }, { notifyAuth: false }),
    cancel: requestId => { void pluginCommand('cancel', { requestId }).catch(() => {}); },
    release: releaseMedia,
    warm: async (media, params, signal) => {
      if (!viewActive.current || !playing.current || document.hidden || signal.aborted) return false;
      const args = params.args as { playlistId?: string; episodeId: string };
      const saved = await pluginCommand<LocalProgress | null>('library.progress.get', { pluginId: plugin.meta.id, mediaId, playlistId: args.playlistId, episodeId: args.episodeId });
      if (!viewActive.current || !playing.current || document.hidden || signal.aborted) return false;
      const result = await pluginCommand<{ bytes: number }>('media.preload', { sessionId: media.sessionId, positionSec: resumablePosition(saved) || 0 });
      return result.bytes > 0;
    },
    stopWarm: sessionId => { void pluginCommand('media.preload.cancel', { sessionId }).catch(() => {}); },
    activate: sessionId => pluginCommand('media.activity', { sessionId, playing: true }),
  }), [plugin.meta.id, plugin.revision, mediaId]);
  const environmentKey = JSON.stringify(host.plugins.map(p => [p.meta.id, p.revision, p.enabled, p.endpoint?.url]));
  const preparationKey = (ep: Episode, listId: string | undefined, chosen: PlaybackSelection) => JSON.stringify([environmentKey, mediaId, listId, ep.id, chosen]);
  useEffect(() => {
    const clear = () => prefetch.clear();
    const hidden = () => { if (document.hidden) clear(); };
    const success = onPluginAuthSuccess(clear), failure = onPluginAuthFailure(clear);
    window.addEventListener('hpp.changed', clear);
    window.addEventListener('hpp.proxy.changed', clear);
    document.addEventListener('visibilitychange', hidden);
    return () => {
      clear(); success(); failure();
      window.removeEventListener('hpp.changed', clear);
      window.removeEventListener('hpp.proxy.changed', clear);
      document.removeEventListener('visibilitychange', hidden);
    };
  }, [prefetch, environmentKey]);
  useEffect(() => { if (!active || !fullPlayback || detailOpen) prefetch.clear(); }, [active, fullPlayback, detailOpen, prefetch]);
  const canPlay = plugin.enabled && ["ready", "unloaded"].includes(plugin.status);
  const canPlayRef = useRef(canPlay); canPlayRef.current = canPlay;
  const environmentKeyRef = useRef(environmentKey); environmentKeyRef.current = environmentKey;
  const progress = useMemo(() => pluginProgressReporter(plugin.meta.id, mediaId, plugin.methods.includes("progress.report")), [plugin.meta.id, mediaId, plugin.revision]);
  useEffect(() => () => progress.pause(), [progress]);
  const save = async (completed = false) => {
    const c = current.current, d = detailRef.current, seconds = position.current;
    if (!session.current || !c || !d || awaitingLinkedPlayback.current || (handoff &&
      (handoffOutcome.current === "pending" || handoffOutcome.current === "failed"))) return;
    await pluginCommand("library.put", { pluginId: plugin.meta.id, item: d });
    await pluginCommand("library.progress.set", { pluginId: plugin.meta.id, mediaId, playlistId: c.playlistId, episodeId: c.ep.id, positionSec: seconds, durationSec: c.ep.durationSec || durationRef.current || undefined, completed });
    await latestHost.current.refreshLibrary();
  };
  const saveRef = useRef(save); saveRef.current = save;
  const viewingId = useMemo(() => crypto.randomUUID(), [plugin.revision, mediaId, episode?.id, playlist]);
  useEffect(() => {
    if (!app.isTv || !active || !(fullPlayback || presentation.mode === "feed")) return;
    return registerTvViewing({ id: viewingId, suspend: async () => {
      setSuspendedForHandoff(true);
      await remotePlayback({ kind: "pause" });
      await saveRef.current();
    } });
  }, [app.isTv, active, fullPlayback, presentation.mode, viewingId]);
  useEffect(() => {
    if (detailState?.cacheGeneration === metadataCacheGeneration() && !detailState.stale) {
      storeMetadata(plugin, 'media.getDetail', { id: mediaId }, detailState.detail, true);
    }
  }, [detailState]);
  useEffect(() => {
    if (!needsDetail) return;
    let live = true;
    const cacheGeneration = metadataCacheGeneration();
    void metadataRequest.read<MediaDetail>(plugin, 'media.getDetail', { id: mediaId }, detailRound > 0,
      (saved, meta) => {
        if (!live) return;
        setSnapshot(saved);
        setDetailState(prev => prev && !prev.stale ? prev : { detail: saved, cacheGeneration, stale: !meta.fresh });
        const list = saved.playlists.find(candidate => candidate.id === entry?.lastProgress?.playlistId) ?? saved.playlists[0];
        if (list?.id) setPlaylist(prev => prev || list.id);
        if (list?.next) {
          void contentSnapshot<Page<Episode>>(plugin, 'media.listEpisodes',
            { mediaId, playlistId: list.id, cursor: list.next, limit: 100 }).then(page => {
            if (!live || !page) return;
            const ids = new Set(list.episodes.map(ep => ep.id));
            const patchList = (source: MediaDetail): MediaDetail => ({
              ...source,
              playlists: source.playlists.map(candidate =>
                candidate.id === list.id ? { ...candidate, episodes: [...candidate.episodes, ...page.items.filter(ep => !ids.has(ep.id))] } : candidate,
              ),
            });
            setSnapshot(current => current === saved ? patchList(saved) : current);
            setDetailState(prev => prev && prev.detail === saved ? { ...prev, detail: patchList(prev.detail) } : prev);
          }).catch(() => {});
        }
      }).then(d => {
      if (!live) return;
      setDetailState({ detail: d, cacheGeneration, stale: false });
      const currentEpId = current.current?.ep.id;
      const currentListId = current.current?.playlistId;
      const liveList = currentEpId ? (
        d.playlists.find(p => p.id === currentListId && p.episodes.some(ep => ep.id === currentEpId))
        || d.playlists.find(p => p.episodes.some(ep => ep.id === currentEpId))
      ) : undefined;
      const chosenList = liveList
        || (currentListId ? d.playlists.find(p => p.id === currentListId) : undefined)
        || d.playlists.find(p => p.id === entry?.lastProgress?.playlistId)
        || d.playlists[0];
      setPlaylist(chosenList?.id || "");
      if (liveList && current.current) {
        const liveEpisode = liveList.episodes.find(ep => ep.id === current.current!.ep.id)!;
        current.current = { ep: liveEpisode, playlistId: liveList.id }; setEpisode(liveEpisode);
      } else if (current.current && chosenList && chosenList.id === currentListId && chosenList.next && plugin.methods.includes("media.listEpisodes")) {
        const targetId = current.current.ep.id;
        void (async () => {
          let list = chosenList;
          const cursors = new Set<string>();
          while (!list.episodes.some(ep => ep.id === targetId) && list.next && !cursors.has(list.next)) {
            cursors.add(list.next);
            const page = await metadataRequest.read<Page<Episode>>(plugin, "media.listEpisodes", { mediaId, playlistId: list.id, cursor: list.next, limit: 100 });
            if (!live) return;
            const known = new Set(list.episodes.map(ep => ep.id));
            list = { ...list, next: page.next === list.next ? null : page.next, episodes: [...list.episodes, ...page.items.filter(ep => { if (known.has(ep.id)) return false; known.add(ep.id); return true; })] };
          }
          if (!live) return;
          const loaded = list;
          mergeDetail(cacheGeneration, old => ({ ...old, playlists: old.playlists.map(p => p.id === loaded.id ? loaded : p) }));
          const liveEpisode = loaded.episodes.find(ep => ep.id === targetId);
          if (liveEpisode && current.current?.ep.id === targetId && current.current.playlistId === loaded.id) {
            current.current = { ep: liveEpisode, playlistId: loaded.id };
            setEpisode(liveEpisode);
          }
        })().catch(() => {});
      }
      if (entry?.tracking) {
        const preferredId = entry.trackingPlaylistId ?? entry.lastProgress?.playlistId;
        if (!trackingPlaylist(d, preferredId)?.next) {
          void syncTracking(metadataRequest, { pluginId: plugin.meta.id, detail: d, preferredId })
            .then(() => host.refreshLibrary()).catch(e => { if (live) setError(pluginError(e)); });
        }
      }
    }).catch(e => { if (live && e?.code !== 'CANCELLED') setError(pluginError(e)); });
    return () => { live = false; };
  }, [plugin.meta.id, plugin.revision, mediaId, metadataRequest, needsDetail, detailRound]);
  useEffect(() => () => {
    autoStarted.current = false;
    startedFromSource.current = false;
    sequence.current++;
    discardTorrent();
    void saveRef.current().catch(() => {});
    const activeSession = session.current;
    session.current = null;
    if (activeSession) {
      if (canPlayRef.current && current.current && !(handoff && handoffOutcome.current === "failed")) {
        recentSessions.park(
          recentSessionKey(environmentKeyRef.current, plugin.meta.id, mediaId, current.current.playlistId, current.current.ep.id, selection.current.serverId),
          activeSession,
          selection.current,
        );
      } else {
        releaseMedia(activeSession.sessionId);
      }
    }
  }, [plugin.meta.id, mediaId]);
  useEffect(() => {
    if (!active || !canPlay) {
      if (!session.current || !canPlay) { autoStarted.current = false; startedFromSource.current = false; }
      progress.pause();
      sequence.current++; request.cancelAll();
      cancelLinkedSearch();
      transitioning.current = false;
      setBusy(false);
      if (!canPlay) { if (session.current) releaseMedia(session.current.sessionId); session.current = null; setMedia(null); }
      void saveRef.current().catch(e => setError(pluginError(e)));
    } else if (current.current && playbackRequested && (failedWhileHidden.current || !session.current || (session.current.playback.expiresAt && session.current.playback.expiresAt <= Date.now() + 5000))) {
      autoStarted.current = true;
      failedWhileHidden.current = false;
      void play(current.current.ep, 'refresh', current.current.playlistId);
    }
  }, [active, canPlay]);
  const play = async (ep: Episode, reason: "play" | "refresh" | "switch" | "fallback" = "play", listId: string | undefined = playlist || undefined, chosen = selection.current, targetStart?: SourceStart,
    target?: "torrent" | "external" | { requestId: string; fileIndex: number }) => {
    cancelLinkedSearch();
    if (typeof target !== "object") discardTorrent();
    if (!viewActive.current || !canPlay) return;
    const replacesHandoff = handoff && handoffOutcome.current === "pending"
      && (listId !== handoff.target.playlistId || ep.id !== handoff.target.episodeId);
    if (replacesHandoff) {
      handoffOutcome.current = "manual";
      reportHandoff?.(handoff.key, { kind: "cancel", reason: "cancelled" }, true);
    } else if (handoffOutcome.current === "failed") {
      handoffOutcome.current = "manual";
    }
    const pendingHandoff = handoff && handoffOutcome.current === "pending";
    const n = ++sequence.current;
    const started = performance.now();
    setBusy(true); setError(""); setDiagnosisId(undefined); transitioning.current = reason !== 'refresh';
    if (reason !== 'refresh') { playing.current = false; progress.pause(); }
    if (reason !== "refresh") { if (!replacesHandoff) void save().catch(() => {}); request.cancelAll(); }
    if (n !== sequence.current) return;
    setEpisode(ep);
    const previousSession = session.current;
    let retryChoices: PreparedMedia["choices"] | undefined;
    let tryFallback = false;
    try {
      if (reason === "play") {
        setChoices(null);
        chosen = { ...chosen, streamIndex: 0, resolverStreamIndex: 0 };
      }
      if (reason === "switch") refreshed.current = false;
      if (reason === "play" || reason === "switch") {
        attempted.current.clear();
        if (!targetStart?.linkedAttempts) {
          linkedAttempts.current.clear();
          awaitingLinkedPlayback.current = false;
        }
      }
      if (targetStart?.linkedAttempts) {
        position.current = targetStart.positionSec ?? 0;
        current.current = { ep, playlistId: listId };
      }
      const explicitPosition = targetStart?.restart || targetStart?.linkedAttempts ? targetStart.positionSec : undefined;
      selection.current = chosen;
      const { serverId, ...options } = chosen;
      const prepared = async (): Promise<{ media: PreparedMedia; restoredSelection?: PlaybackSelection }> => {
        if (reason === 'play') {
          const cached = await prefetch.take(preparationKey(ep, listId, chosen));
          if (cached) { playbackTiming(cached.sessionId, 'prepared-hit', started); return { media: cached }; }
          if (!target) {
            const parked = await recentSessions.take(recentSessionKey(environmentKey, plugin.meta.id, mediaId, listId, ep.id, chosen.serverId));
            if (parked) {
              playbackTiming(parked.media.sessionId, 'recent-hit', started);
              return { media: parked.media, restoredSelection: parked.selection };
            }
          }
        } else prefetch.clear();
        if (n !== sequence.current) throw { code: 'CANCELLED' };
        if (typeof target === "object") {
          pendingTorrent.current = null;
          return { media: await request<PreparedMedia>("media.torrent.select", { fileIndex: target.fileIndex }, target.requestId) };
        }
        if (reason === 'refresh' && previousSession) return { media: await request<PreparedMedia>('media.refresh', { sessionId: previousSession.sessionId, version: previousSession.version }) };
        return { media: await request<PreparedMedia>("media.prepare", { id: plugin.meta.id, ...options, allowTorrent: target === "torrent", allowExternal: target === "external", args: { mediaId, episodeId: ep.id, playlistId: listId, serverId, reason: reason === "refresh" ? "refresh" : "play" } }) };
      };
      const [preparedResult, savedResult] = await Promise.allSettled([
        prepared(),
        reason === 'play' && !pendingHandoff && explicitPosition === undefined ? request<LocalProgress | null>('library.progress.get', { pluginId: plugin.meta.id, mediaId, playlistId: listId, episodeId: ep.id }) : Promise.resolve(null),
      ]);
      if (n !== sequence.current || savedResult.status === 'rejected') {
        if (preparedResult.status === 'fulfilled' && preparedResult.value.media.sessionId !== previousSession?.sessionId) releaseMedia(preparedResult.value.media.sessionId);
        if (preparedResult.status === "rejected" && preparedResult.reason?.playbackChoices?.torrentFiles) {
          cancelTorrentSelection(preparedResult.reason.playbackChoices.torrentFiles.requestId);
        }
        if (savedResult.status === 'rejected') throw savedResult.reason;
        return;
      }
      if (preparedResult.status === 'rejected') {
        const options = preparedResult.reason?.playbackChoices;
        if (!options?.resolverRoute && !options?.external && !options?.source?.streams?.some((stream: { kind?: string }) => stream.kind === "torrent" || stream.kind === "external")) throw preparedResult.reason;
      }
      if (reason === 'play') {
        if (remoteAutoNext.current === false && (current.current?.ep.id !== ep.id || current.current?.playlistId !== listId)) remoteAutoNext.current = undefined;
        position.current = pendingHandoff ? handoff.target.positionSec : explicitPosition ?? resumablePosition(savedResult.value) ?? targetStart?.positionSec ?? 0; refreshed.current = false;
        progress.select(ep.id, position.current);
        current.current = { ep, playlistId: listId };
      }
      if (preparedResult.status === 'rejected') throw preparedResult.reason;
      const { media: r, restoredSelection } = preparedResult.value;
      selection.current = rememberPlaybackSelection(r, restoredSelection ?? chosen);
      r.requestedAt = started;
      session.current = r; setMedia(r); setChoices(r.choices);
      bufferAhead.current = 0; durationRef.current = 0; playing.current = false;
      if (previousSession && previousSession.sessionId !== r.sessionId) releaseMedia(previousSession.sessionId);
      playbackTiming(r.sessionId, 'prepared', started);
      void save().catch(e => setError(pluginError(e)));
      return r.choices.resolverRoute;
    } catch (e) {
      if (n !== sequence.current) return;
      const code = typeof e === "object" && e && "code" in e ? e.code : null;
      const available = (e as { playbackChoices?: PreparedMedia["choices"] } | null)?.playbackChoices;
      const selected = available?.resolver ?? available?.source;
      const waitingForTorrent = code === "INTERACTION_REQUIRED" && (available?.torrentFiles
        || selected?.streams[selected.streamIndex]?.kind === "torrent");
      if (!waitingForTorrent) {
        failHandoff(code === "AUTH_REQUIRED" || code === "AUTH_EXPIRED" ? "loginRequired"
          : available?.resolverRoute ? "resolverRequired" : "playbackFailed");
      }
      setEpisode(current.current?.ep || ep); setError(pluginError(e));
      setDiagnosisId((e as { diagnosisId?: string } | null)?.diagnosisId);
      if (available) {
        setChoices(available);
        pendingTorrent.current = available.torrentFiles?.requestId ?? null;
      }
      const recoverable = typeof code === "string" && ![
        "CANCELLED", "AUTH_REQUIRED", "AUTH_EXPIRED", "CONTENT_LOCKED", "INTERACTION_REQUIRED", "OFFLINE",
      ].includes(code);
      if (recoverable && (reason === "refresh" || reason === "fallback" || targetStart?.linkedAttempts)) {
        tryFallback = true;
        retryChoices = available ?? previousSession?.choices;
      }
      if (reason === "play" && available && (available.resolverRoute || available.source.streams.some(stream => stream.kind === "torrent" || stream.kind === "external"))) {
        if (session.current) releaseMedia(session.current.sessionId);
        session.current = null; setMedia(null); setEpisode(ep);
        current.current = { ep, playlistId: listId };
      }
    } finally {
      if (n === sequence.current) {
        transitioning.current = false;
        setBusy(false);
        if (tryFallback) continueAfterFailure(ep, listId, retryChoices);
      }
    }
  };
  useEffect(() => {
    if (!start || !active || !canPlay || startedFromSource.current) return;
    if (handoff) {
      startedFromSource.current = true;
      if (plugin.revision !== handoff.pluginRevision) { failHandoff("sourceUnavailable"); return; }
      setPlaylist(handoff.target.playlistId);
      void play(handoff.episode, "play", handoff.target.playlistId);
      return;
    }
    if (!sourceStart) return;
    if (sourceStart.playlistId === undefined) {
      startedFromSource.current = true;
      void play({ id: sourceStart.episodeId, index: 1 }, "play", undefined);
      return;
    }
    const fastResume = !!sourceStart.resume || recentSessions.has(
      recentSessionKey(environmentKey, plugin.meta.id, mediaId, sourceStart.playlistId, sourceStart.episodeId, selection.current.serverId),
    );
    if (fastResume) {
      startedFromSource.current = true;
      const source = detail ?? snapshot;
      const list = source?.playlists.find(p => p.id === sourceStart.playlistId);
      const ep = list?.episodes.find(e => e.id === sourceStart.episodeId);
      if (ep?.locked) {
        setError(ep.lockReason || "候选分集已变化或不可播放，请重新选择分集。");
        return;
      }
      setPlaylist(sourceStart.playlistId);
      void play(ep ?? { id: sourceStart.episodeId, index: 1 }, "play", sourceStart.playlistId, selection.current, sourceStart);
      return;
    }
    if (!detail) return;
    startedFromSource.current = true;
    let live = true;
    const cacheGeneration = metadataCacheGeneration();
    setLocatingEpisode(true);
    void (async () => {
      let list = detail.playlists.find(p => p.id === sourceStart.playlistId);
      const cursors = new Set<string>();
      while (list && !list.episodes.some(e => e.id === sourceStart.episodeId) && list.next && !cursors.has(list.next) && plugin.methods.includes("media.listEpisodes")) {
        cursors.add(list.next);
        const page = await metadataRequest.read<Page<Episode>>(plugin, 'media.listEpisodes', { mediaId, playlistId: list.id, cursor: list.next, limit: 100 });
        if (!live) return;
        const ids = new Set(list.episodes.map(e => e.id));
        list = { ...list, next: page.next, episodes: [...list.episodes, ...page.items.filter(e => { if (ids.has(e.id)) return false; ids.add(e.id); return true; })] };
      }
      if (!live) return;
      const ep = list?.episodes.find(e => e.id === sourceStart.episodeId);
      if (!list || !ep || ep.locked) { setError("候选分集已变化或不可播放，请重新选择分集。"); return; }
      const loadedList = list;
      mergeDetail(cacheGeneration, old => ({ ...old, playlists: old.playlists.map(p => p.id === loadedList.id ? loadedList : p) }));
      setPlaylist(list.id); void play(ep, "play", list.id, selection.current, sourceStart);
    })().catch(e => { if (live) setError(pluginError(e)); }).finally(() => { if (live) setLocatingEpisode(false); });
    return () => { live = false; };
  }, [start, !!detail, active, canPlay]);
  const autoStarted = useRef(false);
  useEffect(() => {
    if (!playbackRequested || (!detail && !entryEpisodeId) || start || !active || !canPlay || autoStarted.current) return;
    autoStarted.current = true;
    if (previewing && entryEpisodeId) { void play({ id: entryEpisodeId, index: 1 }, "play", undefined); return; }
    if (!detail) return;
    let live = true;
    const cacheGeneration = metadataCacheGeneration();
    setLocatingEpisode(true);
    void (async () => {
      const resume = entry?.lastProgress;
      let list = detail.playlists.find(p => p.id === resume?.playlistId) || detail.playlists[0];
      if (!list) { setError("暂无可播放分集"); return; }
      const wanted = entryEpisodeId || resume?.episodeId;
      const cursors = new Set<string>();
      while ((!list.episodes.length || (wanted && !list.episodes.some(e => e.id === wanted))) && list.next && !cursors.has(list.next) && plugin.methods.includes("media.listEpisodes")) {
        cursors.add(list.next);
        const page = await metadataRequest.read<Page<Episode>>(plugin, 'media.listEpisodes', {mediaId,playlistId:list.id,cursor:list.next,limit:100});
        if (!live) return;
        const known = new Set(list.episodes.map(e=>e.id));
        list={...list,next:page.next,episodes:[...list.episodes,...page.items.filter(e=>!known.has(e.id))]};
      }
      if (!live) return;
      const loaded = list;
      mergeDetail(cacheGeneration, old => ({ ...old, playlists: old.playlists.map(p => p.id === loaded.id ? loaded : p) }));
      const first=list.episodes.find(e=>e.id===wanted) || list.episodes[0];
      setPlaylist(list.id);
      if (!first || first.locked) { setError(first?.lockReason || "请选择可播放的分集"); return; }
      void play(first,"play",list.id);
    })().catch(e=>{if(live)setError(pluginError(e));}).finally(()=>{if(live)setLocatingEpisode(false);});
    return()=>{live=false;};
  }, [!!detail, start, active, canPlay, playbackRequested]);
  const selectPlayback = (update: Partial<PlaybackSelection>, kind?: string) => {
    const c = current.current;
    const target = kind === "torrent" || kind === "external" ? kind : undefined;
    if (c) void play(c.ep, "switch", c.playlistId, { ...selection.current, ...update }, undefined, target);
  };
  const chooseTorrent = (fileIndex: number) => {
    const requestId = pendingTorrent.current;
    const c = current.current;
    if (requestId && c) void play(c.ep, "switch", c.playlistId, selection.current, undefined, { requestId, fileIndex });
  };
  const failedMessage = "播放失败，已尝试可用播放流，可手动切换线路或重试。";
  function continueAfterFailure(ep: Episode, listId: string | undefined, options: PreparedMedia["choices"] | undefined) {
    const key = (s: PlaybackSelection) => JSON.stringify([s.serverId, s.streamIndex, s.resolverId, s.resolverStreamIndex]);
    attempted.current.add(key(selection.current));
    const alternatives: PlaybackSelection[] = [];
    if (options?.resolver) for (const stream of options.resolver.streams) {
      if (stream.kind !== "torrent" && stream.kind !== "external") alternatives.push({ ...selection.current, resolverStreamIndex: stream.index });
    }
    for (const stream of options?.source.streams ?? []) {
      if (stream.kind !== "torrent" && stream.kind !== "external" && stream.index !== selection.current.streamIndex) {
        alternatives.push({ ...selection.current, streamIndex: stream.index, resolverStreamIndex: 0 });
      }
    }
    const next = host.prefs.playbackFallback && alternatives.find(s => !attempted.current.has(key(s)));
    if (next) {
      attempted.current.add(key(next));
      void play(ep, "fallback", listId, next);
    } else if (host.prefs.playbackFallback && (!handoff || handoffOutcome.current !== "pending") && navigator.onLine) {
      void resumeFromLinkedSource(ep);
    } else {
      failHandoff("playbackFailed");
      setError(failedMessage);
    }
  }
  async function resumeFromLinkedSource(ep: Episode) {
    if (linkedSearch.current || !viewActive.current) return;
    const controller = new AbortController();
    linkedSearch.current = controller;
    const { signal } = controller;
    const positionSec = position.current;
    linkedAttempts.current.add(libraryKey(plugin.meta.id, mediaId));
    setError("正在查找已关联片源…");
    try {
      const records = await linkedRequest<LibraryEntry[]>("library.sources.get", { pluginId: plugin.meta.id, mediaId });
      const linked = records.filter(entry => !linkedAttempts.current.has(libraryKey(entry.pluginId, entry.mediaId)) &&
        host.discoverySources.some(source => source.meta.id === entry.pluginId && source.methods.includes("media.getDetail")));
      const result = await findLinkedResumeCandidates({
        current: ep, linked, positionSec, signal,
        readDetail: ({ pluginId, item }) => linkedRequest<MediaDetail>("call", {
          id: pluginId, method: "media.getDetail", args: { id: item.id },
        }),
        readPage: ({ pluginId, item }, playlistId, cursor) => linkedRequest<Page<Episode>>("call", {
          id: pluginId, method: "media.listEpisodes", args: { mediaId: item.id, playlistId, cursor, limit: 100 },
        }),
      });
      if (signal.aborted || !viewActive.current) return;
      if (result.kind === "resume") {
        await save();
        if (signal.aborted || !viewActive.current) return;
        const { pluginId, item } = result.candidate;
        onSwitch(pluginId, item.id, { ...result.start, linkedAttempts: [...linkedAttempts.current] });
      } else {
        setError(failedMessage);
        if (result.kind === "choose") {
          setLinkedChoice(result.choice);
          setSwitching(true);
        }
      }
    } catch (cause) {
      if (!signal.aborted) setError(pluginError(cause));
    } finally {
      if (linkedSearch.current === controller) linkedSearch.current = null;
    }
  }
  const failed = () => {
    if (busy || linkedSearch.current) return;
    if (!active) { failedWhileHidden.current = true; return; }
    const c = current.current; if (!c) return;
    if (!refreshed.current) { refreshed.current = true; void play(c.ep, "refresh", c.playlistId); }
    else continueAfterFailure(c.ep, c.playlistId, choices ?? undefined);
  };
  const currentList = detail?.playlists.find(p => p.id === playlist);
  const setTracking = async (enabled: boolean, preferredId = playlist) => {
    if (trackingBusy) return false;
    if (enabled === !!entry?.tracking) return true;
    setTrackingBusy(true);
    try {
      const target = detail ?? await metadataRequest.read<MediaDetail>(plugin, 'media.getDetail', { id: mediaId });
      if (!viewActive.current) return false;
      if (!enabled) await host.put(plugin.meta.id, target, { tracking: false });
      else {
        await syncTracking(metadataRequest, { pluginId: plugin.meta.id, detail: target, preferredId, enable: true });
        await host.refreshLibrary();
      }
      return true;
    } catch (cause) { setError(pluginError(cause)); return false; }
    finally { setTrackingBusy(false); }
  };
  const more = async (list = currentList) => {
    if (!list?.next || loadingMore) return;
    setLoadingMore(true); setBusy(true);
    const cacheGeneration = metadataCacheGeneration();
    try {
      const result = await metadataRequest.read<Page<Episode>>(plugin, 'media.listEpisodes', { mediaId, playlistId: list.id, cursor: list.next, limit: 100 });
      mergeDetail(cacheGeneration, d => ({ ...d, playlists: d.playlists.map(p => p.id === list.id && p.next === list.next ? { ...p, episodes: [...p.episodes, ...result.items.filter(e => !p.episodes.some(old => old.id === e.id))], next: result.next === list.next ? null : result.next } : p) }));
    } catch (e) { setError(pluginError(e)); } finally { setLoadingMore(false); setBusy(false); }
  };
  const chooseList = (id: string) => {
    manualEpisodePage.current = false;
    setEpisodePage(0); setPlaylist(id); const old = current.current?.ep, list = detail?.playlists.find(p => p.id === id);
    const aligned = old && list && alignedEpisode(old, list.episodes);
    if (aligned) { setEpisode(aligned); setError("已按季集编号定位，请选择分集播放。"); }
    else { setEpisode(null); if (old) setError("无法唯一对齐季集编号，请重新选集。"); }
  };
  const resume = entry?.lastProgress;
  const displayedDetail = detail || snapshot;
  const fallbackItem = entryItem || entry?.item;
  const rawDisplayedItem = displayedDetail || item;
  const displayedItem = rawDisplayedItem && fallbackItem ? {
    ...rawDisplayedItem,
    type: rawDisplayedItem.type ?? fallbackItem.type,
    tags: rawDisplayedItem.tags?.length ? rawDisplayedItem.tags : fallbackItem.tags,
  } : rawDisplayedItem;
  const displayedItemType = displayedItem?.type && displayedItem.type !== "other" ? displayedItem.type : undefined;
  const hasCatalog = plugin.methods.includes("catalog.getCategories");
  const hasSearch = plugin.methods.includes("search.search");
  const canOpenCategory = hasCatalog || hasSearch || host.prefs.categoryMode === "type";
  const openCategory = (chip: DetailCategoryChip) => {
    const labelType = inferTypeAndSubTagFromLabel(chip.label, displayedItemType).types[0];
    const resolvedType = chip.mediaType ?? displayedItemType ?? labelType;
    if (!hasCatalog && !hasSearch && (!resolvedType || host.prefs.categoryMode !== "type")) return;
    cancelLinkedSearch();
    discardTorrent();
    if (document.fullscreenElement) void document.exitFullscreen().catch(() => {});
    if (isMobile && !isAndroidTv) void setMobileOrientation(false).catch(() => {});
    setDetailOpen(false);
    setFullPlayback(false);
    app.setFs(false);
    app.setClean(false);
    app.setTheater(false);
    const useTypeView = host.prefs.categoryMode === "type" && (hasCatalog || !!resolvedType);
    if (!hasCatalog && !useTypeView && hasSearch) {
      app.openSearch(chip.label);
      return;
    }
    app.openCategory({
      pluginId: plugin.meta.id,
      label: chip.label,
      mediaType: chip.mediaType,
      itemType: displayedItemType,
      nonce: crypto.randomUUID(),
    });
  };
  const cover = previewing ? displayedItem?.backdrop || displayedItem?.cover : displayedItem?.cover;
  const posterAsset = usePreparedAssets(plugin.meta.id, cover ? [cover] : []);
  const poster = posterAsset.urls[0];
  const posterPending = (needsDetail && !displayedItem && !error) || posterAsset.pending;
  const previousEpisode = currentList?.episodes[(currentList?.episodes.findIndex(e=>e.id===episode?.id) ?? 0)-1];
  const nextEpisode = currentList?.episodes[(currentList?.episodes.findIndex(e=>e.id===episode?.id) ?? -1)+1];
  const prepareNext = () => {
    if (!active || document.hidden || !fullPlayback || detailOpen || busy || remoteAutoNext.current === false || !playing.current || !currentList || !session.current || current.current?.playlistId !== currentList.id || current.current?.ep.id !== episode?.id || bufferAhead.current < Math.min(12, durationRef.current > 0 ? Math.max(2,durationRef.current-position.current-.2) : 12)) return;
    if (!nextEpisode && currentList.next && plugin.methods.includes('media.listEpisodes')) {
      const cursor = currentList.next, listId = currentList.id;
      if (pagePending.current === JSON.stringify([listId, cursor])) return;
      pagePending.current = JSON.stringify([listId, cursor]);
      const cacheGeneration = metadataCacheGeneration();
      void metadataRequest.read<Page<Episode>>(plugin, 'media.listEpisodes', { mediaId, playlistId: listId, cursor, limit: 100 }).then(page => {
        mergeDetail(cacheGeneration, d => ({ ...d, playlists: d.playlists.map(p => p.id !== listId || p.next !== cursor ? p : {
          ...p, next: page.next === cursor ? null : page.next,
          episodes: [...p.episodes, ...page.items.filter(e => !p.episodes.some(old => old.id === e.id))],
        }) }));
      }).catch(() => {});
      return;
    }
    if (!nextEpisode || nextEpisode.locked) return;
    const chosen = { ...selection.current, streamIndex: 0, resolverStreamIndex: 0 };
    const { serverId, ...options } = chosen;
    prefetch.offer(preparationKey(nextEpisode, currentList.id, chosen), { id: plugin.meta.id, ...options,
      args: { mediaId, episodeId: nextEpisode.id, playlistId: currentList.id, serverId, reason: 'preload' },
    }, durationRef.current > 0 && durationRef.current - position.current < 60);
  };
  const advancing = useRef(false);
  const advanceEpisode = async (direction: number, list = currentList, from = episode) => {
    if (busy || advancing.current || !active || !from || !list) return;
    advancing.current = true;
    try {
      let target = list.episodes[list.episodes.findIndex(ep => ep.id === from.id) + direction];
      if (!target && direction > 0 && list.next && plugin.methods.includes('media.listEpisodes')) {
        setBusy(true);
        const cacheGeneration = metadataCacheGeneration();
        const result = await metadataRequest.read<Page<Episode>>(plugin, 'media.listEpisodes', { mediaId, playlistId: list.id, cursor: list.next, limit: 100 });
        const added = result.items.filter(e => !list.episodes.some(old => old.id === e.id));
        mergeDetail(cacheGeneration, d => ({ ...d, playlists: d.playlists.map(p => p.id === list.id ? { ...p, episodes: [...p.episodes, ...added], next: result.next === list.next ? null : result.next } : p) }));
        target = added[0];
      }
      if (!viewActive.current) return;
      if (target && !target.locked) {
        setPlaylist(list.id);
        await play(target, "play", list.id, selection.current, direction < 0 ? {
          episodeId: target.id, playlistId: list.id, positionSec: 0, restart: true,
        } : undefined);
      }
      else if (target?.locked) setError(target.lockReason || '该分集暂不可播放');
    } catch (e) { if ((e as { code?: string }).code !== 'CANCELLED') setError(pluginError(e)); }
    finally { advancing.current = false; setBusy(false); }
  };
  const refresh = () => { const c=current.current; if(c){refreshed.current=false;attempted.current.clear();linkedAttempts.current.clear();void play(c.ep,"refresh",c.playlistId);} };
  const beginEpisode = (ep: Episode, listId = playlist || undefined) => {
    setPlayIntent(v=>v+1);
    setFullPlayback(true); setDetailOpen(false); autoStarted.current = true;
    if (current.current?.ep.id === ep.id && current.current.playlistId === listId && media) return;
    void play(ep, "play", listId);
  };
  const beginPlayback = () => {
    setPlayIntent(v=>v+1);
    setNeedsDetail(true);
    if (!detail && !media && !busy && !current.current && resume) {
      const snapshotListForResume = snapshot?.playlists.find(p => p.id === resume.playlistId);
      const snapshotEp = snapshotListForResume?.episodes.find(ep => ep.id === resume.episodeId);
      if (snapshotEp?.locked) {
        setError(snapshotEp.lockReason || "请选择可播放的分集");
        return;
      }
      setFullPlayback(true); setDetailOpen(false); autoStarted.current = true;
      if (resume.playlistId !== undefined) setPlaylist(resume.playlistId);
      void play(snapshotEp ?? { id: resume.episodeId, index: 1 }, "play", resume.playlistId);
      return;
    }
    if (current.current && current.current.playlistId !== (playlist || undefined)) {
      const first = currentList?.episodes.find(ep=>!ep.locked);
      if (first) beginEpisode(first);
      else setError("请先加载并选择可播放分集。");
      return;
    }
    setFullPlayback(true); setDetailOpen(false);
    if (!media && !busy) {
      if (current.current) { autoStarted.current = true; void play(current.current.ep, "refresh", current.current.playlistId); }
      else { autoStarted.current = false; }
    }
  };
  const highlighted = episode?.id || resume?.episodeId;
  useEffect(() => {
    if (!detailOpen) {
      manualEpisodePage.current = false;
      return;
    }
    if (manualEpisodePage.current || !currentList?.episodes.length || !highlighted) return;
    const index = currentList.episodes.findIndex(ep => ep.id === highlighted);
    if (index >= 0) setEpisodePage(Math.floor(index / 50));
  }, [detailOpen, currentList, highlighted]);
  const pagedEpisodes = currentList?.episodes.slice(episodePage * 50, (episodePage + 1) * 50) || [];
  const snapshotList = snapshot?.playlists.find(list => list.id === (playlist || entry?.lastProgress?.playlistId)) ?? snapshot?.playlists[0];
  const displayList = currentList ?? snapshotList;
  const updatedEpisodes = displayedItem?.episodeCount;
  const totalEpisodes = displayedItem?.totalEpisodes;
  const episodeSummary = totalEpisodes !== undefined
    ? updatedEpisodes !== undefined && updatedEpisodes !== totalEpisodes ? `已更新 ${updatedEpisodes} / 共 ${totalEpisodes} 集` : `共 ${totalEpisodes} 集`
    : updatedEpisodes !== undefined ? `已更新 ${updatedEpisodes} 集`
    : displayList ? `已加载 ${displayList.episodes.length} 集` : "";
  const remoteTv = app.isTv || app.desktopTvMode;
  const playingEpisode = current.current?.ep;
  const playingList = remoteTv ? detail?.playlists.find(list => list.id === current.current?.playlistId) : undefined;
  const remoteEpisodeItems = useMemo(() => (playingList?.episodes ?? []).map((ep, offset) => {
    const season = ep.season === undefined ? "" : detail?.seasons?.find(s => s.number === ep.season)?.label ?? (ep.season ? `第 ${ep.season} 季` : "特别篇");
    const number = ep.label || String(ep.episodeNumber ?? ep.index);
    const label = /^\d+(?:\.\d+)?$/.test(number) ? `第 ${number} 集` : number;
    return { index: offset + 1, label: season ? `${season} · ${label}` : label, locked: !!ep.locked };
  }), [playingList?.episodes, detail?.seasons]);
  const playingOffset = playingList?.episodes.findIndex(ep => ep.id === playingEpisode?.id) ?? -1;
  const playingPrevious = playingList?.episodes[playingOffset - 1];
  const playingNext = playingList?.episodes[playingOffset + 1];
  const canLoadMore = !!playingList?.next && plugin.methods.includes("media.listEpisodes");
  const selectPlayingEpisode = (target: Episode | undefined) => {
    if (!playingList || !target || target.locked || busy) return false;
    setPlaylist(playingList.id);
    beginEpisode(target, playingList.id);
    return true;
  };
  const remoteEpisodes = remoteTv && fullPlayback && active && !detailOpen && playingEpisode && canPlay ? {
    currentIndex: playingOffset >= 0 ? playingOffset + 1 : undefined,
    currentLabel: remoteEpisodeItems[playingOffset]?.label ?? playingEpisode.label ?? "",
    items: remoteEpisodeItems,
    previous: !busy && playingPrevious && !playingPrevious.locked ? () => void advanceEpisode(-1, playingList, playingEpisode) : undefined,
    next: !busy && playingOffset >= 0 && (playingNext ? !playingNext.locked : canLoadMore) ? () => void advanceEpisode(1, playingList, playingEpisode) : undefined,
    select: !busy && playingList ? (index: number) => selectPlayingEpisode(playingList.episodes[index - 1]) : undefined,
    jump: (number: number, season = playingEpisode.season) => {
      if (!playingList || busy) return false;
      const matches = playingList.episodes.filter(ep => ep.episodeNumber === number && (season === undefined || season === ep.season));
      if (matches.length === 1 && selectPlayingEpisode(matches[0])) return true;
      setPlaylist(playingList.id);
      setEpisodePage(0);
      return false;
    },
    loadMore: !busy && canLoadMore ? () => void more(playingList) : undefined,
  } : undefined;
  const detailLoading = needsDetail && !detail && !error;
  const episodesPanel = <div className="hg-episode-picker"><div className="hg-section-title"><h3>选集</h3><span>{episodeSummary}</span>{(detailLoading || (detailState?.stale && !error)) && <InlineLoading size={13} className="hg-episode-loading">{detailState?.stale ? "正在更新…" : "正在读取…"}</InlineLoading>}
    {canPlay && !!displayList?.episodes.length && (
      <div className="hg-episode-actions">
        {downloadMode && (
          <Button size="sm" disabled={downloadBatchBusy} onClick={() => void queuePageDownloads(pagedEpisodes)}>
            {downloadBatchBusy ? "入队中…" : "下载本页"}
          </Button>
        )}
        <Button size="sm" variant={downloadMode ? "primary" : undefined} onClick={() => setDownloadMode(v => !v)}>
          <IDownload size={14}/>{downloadMode ? "完成" : "下载分集"}
        </Button>
      </div>
    )}
    </div>
    {(detail?.playlists.length || 0) > 1 && <SegmentedControl className="hpp-playlists" label="播放列表" disabled={busy} value={playlist ?? ""} onChange={chooseList} options={(detail?.playlists ?? []).map(p => ({ value: p.id, label: p.label || p.id }))} />}
    {displayList && displayList.episodes.length > 50 && <SegmentedControl className="hg-episode-ranges" label="分集范围" value={String(episodePage)} onChange={v => { manualEpisodePage.current = true; setEpisodePage(Number(v)); }} options={Array.from({ length: Math.ceil(displayList.episodes.length / 50) }, (_, i) => ({ value: String(i), label: `${i * 50 + 1}–${Math.min((i + 1) * 50, displayList.episodes.length)}` }))} />}
    {[...new Set(pagedEpisodes.map(e=>e.season))].map(season=><section key={season??"none"}>{season!==undefined&&<h4>{detail?.seasons?.find(s=>s.number===season)?.label||`第 ${season} 季`}</h4>}<div className="hpp-episodes">{pagedEpisodes.filter(e=>e.season===season).map(ep=>{
      const dl = episodeDownloads[episodeKeyFor(ep.id)];
      return <GlassButton key={ep.id} material="tinted" swell={false} pull={false} title={ep.lockReason||ep.title} className={`hg-ep${highlighted===ep.id?" selected":""}${dl ? " has-download" : ""}`} aria-label={ep.label||`第 ${ep.index} 集`} aria-pressed={downloadMode ? !!dl : highlighted===ep.id} disabled={ep.locked||!canPlay||(!downloadMode&&busy)} onClick={()=>downloadMode ? void queueEpisodeDownload(ep) : beginEpisode(ep)}><span>{ep.episodeNumber??ep.index}</span>{highlighted===ep.id&&!downloadMode&&<i aria-hidden="true"><IActivity size={12}/></i>}{dl&&<i className="hg-ep-dl" aria-hidden="true">{dl.state === "complete" ? <ICheck size={11}/> : <IDownload size={11}/>}</i>}{ep.locked&&<small>不可用</small>}</GlassButton>;
    })}</div></section>)}
    {!detail && !!snapshotList?.episodes.length && <div className="hpp-episodes">{snapshotList.episodes.slice(episodePage * 50, (episodePage + 1) * 50).map(ep =>
      <GlassButton key={ep.id} material="tinted" swell={false} pull={false} className="hg-ep" disabled aria-label={ep.label || `第 ${ep.index} 集`}><span>{ep.episodeNumber ?? ep.index}</span></GlassButton>)}</div>}
    {!displayList?.episodes.length && (detailLoading
      ? <div className="hg-episode-loading-box"><InlineLoading size={15}>正在读取分集…</InlineLoading><div className="hpp-episodes" aria-hidden="true">{Array.from({ length: 10 }, (_, i) => <span key={i} className="hg-ep-skeleton shimmer"/>)}</div></div>
      : <p className="hg-episode-empty">{detail ? "暂无分集，可尝试其他播放列表" : error ? "分集读取失败" : "正在读取分集…"}</p>)}
    {currentList?.next && plugin.methods.includes("media.listEpisodes") && <Button size="sm" className="hg-load-episodes" loading={loadingMore} disabled={busy} onClick={()=>void more()}>{loadingMore ? "加载中…" : "加载更多"}</Button>}</div>;
  const playbackPanel=<><Notice error={error}/>{busy && <InlineLoading>正在准备或切换播放流…</InlineLoading>}<div className="hpp-playback-options" aria-label="播放选择">{choices && <>
    <PlaybackOptions stage="源" choices={choices.source} disabled={busy} onServer={serverId=>selectPlayback({serverId:serverId||undefined,streamIndex:0,resolverStreamIndex:0})} onStream={streamIndex=>selectPlayback({streamIndex,resolverStreamIndex:0}, choices.source.streams[streamIndex]?.kind)}/>
    {choices.resolver && <PlaybackOptions stage="解析器" choices={choices.resolver} disabled={busy} onServer={serverId=>selectPlayback({resolverServers:{...selection.current.resolverServers,[choices.resolver!.pluginId]:serverId},resolverStreamIndex:0})} onStream={resolverStreamIndex=>selectPlayback({resolverStreamIndex}, choices.resolver?.streams[resolverStreamIndex]?.kind)}/>}</>}
    <Button size="sm" disabled={busy||!active} onClick={refresh}>刷新</Button><Button size="sm" disabled={busy||!active} onClick={()=>selectPlayback({serverId:undefined,resolverId:undefined,streamIndex:0,resolverStreamIndex:0,resolverServers:{}})}>恢复默认</Button>
    <Button size="sm" disabled={busy||!detail} onClick={openSourceSwitcher}>换源</Button>
    {current.current && <Button size="sm" disabled={busy || !active} onClick={() => {
      const playing = current.current!;
      void play(playing.ep, "play", playing.playlistId, selection.current, {
        episodeId: playing.ep.id, playlistId: playing.playlistId, positionSec: 0, restart: true,
      });
    }}>从头播放</Button>}
    {choices?.resolverRoute && <ResolverChooser key={choices.resolverRoute.host} route={choices.resolverRoute} busy={busy||!active} select={(resolverId,resolverHost)=>{const c=current.current;return c?play(c.ep,"switch",c.playlistId,{...selection.current,resolverId,resolverHost,resolverStreamIndex:0}):Promise.resolve(undefined);}}/>}</div></>;
  const detailChips = detailCategoryChips(displayedItem);
  const detailPanel=displayedDetail?<><div className="legacy-detail-summary"><CoverImage src={poster} pending={posterPending}/><div><h2>{displayedDetail.title}</h2><p>{plugin.meta.name}</p>{displayedDetail.score!==undefined&&<strong>{displayedDetail.score.toFixed(1)} 分</strong>}<p>{episodeSummary}</p>{detailChips.length>0&&<div className="hg-detail-tags" aria-label="作品分类">{detailChips.map(chip=>canOpenCategory?<button type="button" key={chip.key} className="hg-detail-tag" aria-label={`进入分类 ${chip.label}`} onClick={()=>openCategory(chip)}>{chip.label}</button>:<span key={chip.key}>{chip.label}</span>)}</div>}</div></div><h3>简介</h3><p className="hpp-description">{displayedDetail.description||"暂无简介"}</p>
    <Button size="sm" loading={trackingBusy} disabled={!detail} onClick={()=>void setTracking(!entry?.tracking)}>{entry?.tracking?"取消追更":"追更"}</Button>
    {resume&&detail&&<Button size="sm" disabled={busy} onClick={()=>{const list=detail.playlists.find(p=>p.id===resume.playlistId),ep=list?.episodes.find(e=>e.id===resume.episodeId);if(list&&ep){setPlaylist(list.id);void play(ep,"play",list.id);}else setError("上次分集暂未加载，请加载对应播放列表后选集。");}}>继续观看 · {Math.floor(resume.positionSec)} 秒</Button>}
    {active&&detail&&<MediaInteractions plugin={plugin} detail={detail}/>}<Button size="sm" onClick={manage}>管理插件</Button></>:error?<p>{error}</p>:<LoadingStatus>正在读取作品…</LoadingStatus>;
  const favoriteAction = () => { if (item) void host.put(plugin.meta.id,item,{favorite:!entry?.favorite}).catch(e=>setError(pluginError(e))); };
  const remoteLibraryAction = async (kind: "favorite" | "track") => {
    if (!item || !current.current || busy || !viewActive.current) return "电视当前没有可加入片库的作品。";
    if (kind === "track") return await setTracking(true, current.current.playlistId) ? "已加入本地追更。" : "电视未能加入追更，请查看电视上的提示。";
    if (!entry?.favorite) {
      try { await host.put(plugin.meta.id, item, { favorite: true }); }
      catch (cause) { return `收藏失败，${pluginError(cause)}`; }
    }
    return "已加入本地收藏。";
  };
  return <div className={`legacy-media-page ${fullPlayback ? "hg-watching" : previewing ? "hg-discovering" : "hg-detail-entry"}`}>
    {active && fullPlayback && !media && !busy && choices && !choices.torrentFiles && !choices.external && (() => {
      const requiresSelection = (stream: { kind?: string }) => stream.kind === "torrent" || stream.kind === "external";
      const resolver = choices.resolver?.streams.find(requiresSelection);
      const stream = resolver || choices.source.streams.find(requiresSelection);
      return stream && <div className="absolute inset-x-4 top-4 z-50 hpp-playback-options">
        <Button size="sm" onClick={() => selectPlayback(resolver
          ? { resolverStreamIndex: stream.index } : { streamIndex: stream.index, resolverStreamIndex: 0 }, stream.kind)}>
          {stream.kind === "torrent" ? "播放 BT" : "外部打开"}
        </Button>
      </div>;
    })()}
    {active && choices?.torrentFiles && <div className="absolute inset-x-4 top-4 z-50">
      <TorrentFiles files={choices.torrentFiles.files} busy={busy} onChoose={chooseTorrent} onCancel={() => {
        discardTorrent();
        if (handoff && handoffOutcome.current === "pending") {
          handoffOutcome.current = "failed";
          reportHandoff?.(handoff.key, { kind: "cancel", reason: "cancelled" });
        }
        setChoices({ ...choices, torrentFiles: undefined });
        setError("");
      }}/>
    </div>}
    {active && !busy && choices?.external && <div className="absolute inset-x-4 top-4 z-50">
      <ExternalPlayback key={choices.external.url} target={choices.external} onCancel={() => {
        setChoices(session.current?.choices ?? { ...choices, external: undefined });
        setError("");
      }} onOpened={() => {
        if (session.current) releaseMedia(session.current.sessionId);
        session.current = null;
        setMedia(null);
      }}/>
    </div>}
    {playbackRequested &&
    <PluginPlayer {...presentation} pluginId={plugin.meta.id} handoffEpisode={app.platform === "android" && !app.isTv && fullPlayback
      && !previewing && active && !busy && media && current.current?.playlistId ? {
        playbackId: JSON.stringify([plugin.meta.id, mediaId, current.current.playlistId, current.current.ep.id, media.sessionId]),
        target: { pluginId: plugin.meta.id, mediaId, playlistId: current.current.playlistId, episodeId: current.current.ep.id },
      } : undefined} autoPlay={!suspendedForHandoff}
      initialHandoff={handoff && handoffOutcome.current === "pending" ? {
        positionSec: handoff.target.positionSec,
        onResult: result => {
          if (handoffOutcome.current !== "pending" || !viewActive.current || transitioning.current
              || current.current?.playlistId !== handoff.target.playlistId || current.current.ep.id !== handoff.target.episodeId
              || media?.sessionId !== session.current?.sessionId || media?.version !== session.current?.version) return;
          if (result === "positionUnavailable") {
            failHandoff("positionUnavailable");
            setError("电视上的视频无法定位到手机发送的位置。");
            if (session.current) releaseMedia(session.current.sessionId);
            session.current = null;
            setMedia(null);
            return;
          }
          handoffOutcome.current = "playing";
          reportHandoff?.(handoff.key, { kind: "playing" });
          void save().catch(e => setError(pluginError(e)));
        },
      } : undefined} playIntent={playIntent} mode={fullPlayback ? "full" : presentation.mode} onBeginPlayback={beginPlayback} sourceName={plugin.meta.name} onOpenDetail={openDetail} media={canPlay?media:null} preparing={locatingEpisode || (busy && (transitioning.current || !media))} active={active && !detailOpen && !transitioning.current} position={position.current} error={error} diagnosisId={diagnosisId} onRetry={refresh}
      remoteEpisodes={remoteEpisodes}
      onRemoteLibrary={fullPlayback ? remoteLibraryAction : undefined}
      onRemoteAutoNext={enabled => {
        remoteAutoNext.current = enabled;
        if (enabled) prepareNext();
        else prefetch.clear();
      }}
      previousPreview={fullPlayback ? previousEpisode ? {title:previousEpisode.label || '上一集',poster,posterPending} : undefined : presentation.previousPreview}
      nextPreview={fullPlayback ? nextEpisode ? {title:nextEpisode.label || '下一集',poster,posterPending} : undefined : presentation.nextPreview}
      onPanelChange={panel=>{if(panel==='detail'||panel==='episodes')setNeedsDetail(true);}}
      onRemoteSources={!busy && detail ? openSourceSwitcher : undefined}
      title={displayedItem?.title||presentation.title} author={displayedItem?.author?.name||plugin.meta.name} description={displayedItem?.description} score={displayedItem?.score} poster={poster} posterPending={posterPending}
      qualityLabel={(choices?.resolver || choices?.source)?.streams.find(s=>s.index===(choices?.resolver || choices?.source)?.streamIndex)?.label}
      episodeLabel={episode?.label || (episode && current.current?.playlistId ? String(episode.episodeNumber ?? episode.index) : "")} episodeCount={updatedEpisodes ?? totalEpisodes ?? displayList?.episodes.length}
      social={detail&&active?<MediaInteractions compact plugin={plugin} detail={detail}/>:undefined}
      onBack={fullPlayback ? leavePlayback : onBack} favorite={!!entry?.favorite} onFavorite={item?favoriteAction:undefined}
      onPreviousEpisode={!busy&&previousEpisode&&!previousEpisode.locked?()=>void advanceEpisode(-1):undefined}
      onNextEpisode={!busy&&((nextEpisode&&!nextEpisode.locked)||(!nextEpisode&&currentList?.next&&plugin.methods.includes('media.listEpisodes')))?()=>void advanceEpisode(1):undefined}
      panels={{detail:detailPanel,episodes:episodesPanel,playback:playbackPanel,comments:plugin.methods.includes("comments.list")?<CommentsPanel embedded plugin={plugin} mediaId={mediaId} episodeId={current.current?.ep.id}/>:undefined}}
      onPosition={(t,duration)=>{if(transitioning.current || (media?.sessionId!==session.current?.sessionId || media?.version!==session.current?.version))return;position.current=t;durationRef.current=duration||0;progress.update(t,duration);prepareNext();if(Date.now()-lastSave.current>5000){lastSave.current=Date.now();void save().catch(e=>setError(pluginError(e)));}}}
      onBuffer={seconds=>{bufferAhead.current=seconds;prepareNext();}}
      onWaiting={()=>{playing.current=false;prefetch.stopWarm();}}
      onPlaying={()=>{
        if (transitioning.current || media?.sessionId !== session.current?.sessionId || media?.version !== session.current?.version) return;
        if (suspendedForHandoff) setSuspendedForHandoff(false);
        playing.current = true;
        progress.playing();
        if (awaitingLinkedPlayback.current) {
          awaitingLinkedPlayback.current = false;
          void save().catch(e => setError(pluginError(e)));
        }
        prepareNext();
      }}
      onStopped={()=>{playing.current=false;prefetch.stopWarm();if(transitioning.current || (media?.sessionId!==session.current?.sessionId || media?.version!==session.current?.version))return;progress.pause();void save().catch(e=>setError(pluginError(e)));}}
      onEnded={()=>{
        if(transitioning.current || (media?.sessionId!==session.current?.sessionId || media?.version!==session.current?.version))return;
        progress.end(); void save(true).catch(()=>{});
        const override = remoteAutoNext.current;
        if (override === false) {
          playing.current = false;
          remoteAutoNext.current = undefined;
        }
        if (active && (override ?? host.prefs.autoNext)) {
          if (fullPlayback) void advanceEpisode(1);
          else presentation.onNext?.();
        }
      }} onFailure={failed}/>}
    {detailOpen && active && <MediaDetailSheet item={displayedItem} poster={poster} posterPending={posterPending} source={plugin.meta.name}
      favorite={!!entry?.favorite} tracking={!!entry?.tracking} trackingBusy={trackingBusy} loading={detailLoading}
      onFavorite={favoriteAction} onTrack={()=>void setTracking(!entry?.tracking)}
      onOpenCategory={canOpenCategory ? openCategory : undefined}
      onClose={()=>{setDetailOpen(false);if(!previewing&&!fullPlayback)onBack?.();}}
      error={error} onRetry={()=>{setError("");setDetailRound(v=>v+1);}}>
      {episodesPanel}
      {detail && <div className="hg-detail-secondary"><GlassAccordion variant="tiles" tempo="quick" bounce={false}><GlassAccordionItem value="more"><GlassAccordionTrigger>更多信息</GlassAccordionTrigger><GlassAccordionContent className="flex flex-col items-start gap-2 pt-1 pb-2"><MediaInteractions plugin={plugin} detail={detail}/><Button size="sm" onClick={manage}>管理插件</Button></GlassAccordionContent></GlassAccordionItem></GlassAccordion></div>}
    </MediaDetailSheet>}
    {switching&&detail&&active&&<SourceSwitcher plugin={plugin} detail={detail} previousEpisode={current.current?.ep}
      initialChoice={linkedChoice} getPosition={()=>position.current} beforeSwitch={save} onConfirm={onSwitch}
      onClose={()=>{ setSwitching(false); setLinkedChoice(undefined); }}/>}
  </div>;
}

function PlaybackOptions({ stage, choices, disabled, onServer, onStream }: {
  stage: string; choices: PlaybackChoices; disabled: boolean; onServer: (id: string) => void; onStream: (index: number) => void;
}) {
  return <div>
    {choices.servers.length > 1 && <label>{stage}播放线路<GlassNativeSelect aria-label={`${stage}播放线路`} disabled={disabled} value={choices.serverId || ""} onChange={e => onServer(e.target.value)}>
      <option value="">插件默认</option>{choices.servers.map(server => <option key={server.id} value={server.id}>{server.label || server.id}</option>)}
    </GlassNativeSelect></label>}
    {choices.streams[choices.streamIndex]?.kind === "torrent" && <Button size="sm" disabled={disabled} onClick={() => onStream(choices.streamIndex)}>播放 BT</Button>}
    {choices.streams.length > 1 && <label>{stage}清晰度 / 播放流<GlassNativeSelect aria-label={`${stage}播放流`} disabled={disabled} value={choices.streamIndex} onChange={e => onStream(Number(e.target.value))}>
      {choices.streams.map(stream => <option key={stream.index} value={stream.index}>{stream.label || [stream.height && `${stream.height}p`, stream.codec, stream.format || stream.kind].filter(Boolean).join(" · ") || `播放流 ${stream.index + 1}`}</option>)}
    </GlassNativeSelect></label>}
  </div>;
}
