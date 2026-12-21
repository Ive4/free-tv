import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { onPluginAuthFailure, onPluginAuthSuccess, pluginCommand, pluginError, type InstalledPlugin } from "./client";
import type { MediaItem } from "./protocol";
import { clearMetadataCache } from './metadataCache';
import { emptyUpdateState, pendingUpdates, tickPluginUpdates, type UpdateState } from "./updateClient";
import { usePluginImport } from "./usePluginImport";
import { usePluginUpdates } from "./usePluginUpdates";
import { librarySyncEvent, syncLibrary, type LibrarySyncUpdate } from "./LibrarySync";
import {
  canCheckSource,
  DEFAULT_SOURCE_CHECK_AUTO_DAYS,
  DEFAULT_SOURCE_CHECK_CONCURRENCY,
  DEFAULT_SOURCE_CHECK_QUERY,
  DEFAULT_SOURCE_CHECK_TIMEOUT,
  MAX_SOURCE_CHECK_CONCURRENCY,
  MAX_SOURCE_CHECK_TIMEOUT,
  readLastAutoSourceCheckAt,
  SOURCE_CHECK_AUTO_DAYS_OPTIONS,
  useSourceChecks,
  writeLastAutoSourceCheckAt,
} from "./useSourceChecks";

export interface LocalProgress { pluginId: string; mediaId: string; playlistId?: string; episodeId: string; positionSec: number; durationSec?: number; at: number }
export interface LibraryEntry {
  pluginId: string;
  mediaId: string;
  item: MediaItem;
  favorite: boolean;
  tracking: boolean;
  updatedAt: number;
  lastProgress?: LocalProgress;
  trackingPlaylistId?: string;
  trackingUpdate?: { label: string; at: number };
}
export type CategoryMode = "source" | "type";
export interface Preferences { homeMode: "all" | "single" | "multiple"; homeIds: string[]; order: string[]; hiddenHomeIds: string[]; hiddenSections: string[]; sectionOrder: Record<string, string[]>; searchMode: "all" | "single" | "multiple"; searchIds: string[]; categoryMode: CategoryMode; mature: boolean; playbackFallback: boolean; backgroundPlayback: boolean; autoNext: boolean; homeAutoPlay: boolean; sourceCheckConcurrency: number; sourceCheckTimeoutSec: number; sourceCheckAutoDays: number; sourceCheckDefaultQuery: string }
export type PluginListState =
  | { kind: "loading" }
  | { kind: "ready"; refreshError: string }
  | { kind: "failed"; error: string };
const defaults: Preferences = { homeMode: "all", homeIds: [], order: [], hiddenHomeIds: [], hiddenSections: [], sectionOrder: {}, searchMode: "all", searchIds: [], categoryMode: "source", mature: false, playbackFallback: true, backgroundPlayback: false, autoNext: true, homeAutoPlay: true, sourceCheckConcurrency: DEFAULT_SOURCE_CHECK_CONCURRENCY, sourceCheckTimeoutSec: DEFAULT_SOURCE_CHECK_TIMEOUT, sourceCheckAutoDays: DEFAULT_SOURCE_CHECK_AUTO_DAYS, sourceCheckDefaultQuery: DEFAULT_SOURCE_CHECK_QUERY };
function readPreferences(): Preferences {
  try {
    const raw = JSON.parse(localStorage.getItem("hpp.preferences") || "{}"), p = { ...defaults };
    for (const key of ["homeMode", "searchMode"] as const) if (["all", "single", "multiple"].includes(raw[key])) p[key] = raw[key];
    if (raw.categoryMode === "source" || raw.categoryMode === "type") p.categoryMode = raw.categoryMode;
    for (const key of ["homeIds", "searchIds", "order", "hiddenHomeIds", "hiddenSections"] as const) if (Array.isArray(raw[key])) p[key] = [...new Set<string>(raw[key].filter((v: unknown) => typeof v === "string"))];
    if (raw.sectionOrder && typeof raw.sectionOrder === "object" && !Array.isArray(raw.sectionOrder)) p.sectionOrder = Object.fromEntries(Object.entries(raw.sectionOrder).filter(([,v]) => Array.isArray(v)).map(([id,v]) => [id, [...new Set((v as unknown[]).filter((id): id is string => typeof id === "string"))]]));
    if (Number.isInteger(raw.sourceCheckConcurrency) && raw.sourceCheckConcurrency >= 1 && raw.sourceCheckConcurrency <= MAX_SOURCE_CHECK_CONCURRENCY)
      p.sourceCheckConcurrency = raw.sourceCheckConcurrency;
    if (Number.isInteger(raw.sourceCheckTimeoutSec) && raw.sourceCheckTimeoutSec >= 1 && raw.sourceCheckTimeoutSec <= MAX_SOURCE_CHECK_TIMEOUT)
      p.sourceCheckTimeoutSec = raw.sourceCheckTimeoutSec;
    if (typeof raw.sourceCheckAutoDays === "number" && (SOURCE_CHECK_AUTO_DAYS_OPTIONS as readonly number[]).includes(raw.sourceCheckAutoDays))
      p.sourceCheckAutoDays = raw.sourceCheckAutoDays;
    if (typeof raw.sourceCheckDefaultQuery === "string" && raw.sourceCheckDefaultQuery.trim().length > 0 && raw.sourceCheckDefaultQuery.trim().length <= 200)
      p.sourceCheckDefaultQuery = raw.sourceCheckDefaultQuery.trim();
    p.mature = raw.mature === true; p.playbackFallback = raw.playbackFallback !== false; p.backgroundPlayback = raw.backgroundPlayback === true; p.autoNext = raw.autoNext !== false; p.homeAutoPlay = raw.homeAutoPlay !== false; return p;
  } catch { return defaults; }
}
const Ctx = createContext<{
  plugins: InstalledPlugin[]; sources: InstalledPlugin[]; discoverySources: InstalledPlugin[]; library: LibraryEntry[]; error: string; pluginList: PluginListState;
  reload: () => Promise<void>; refreshLibrary: () => Promise<void>; prefs: Preferences; setPrefs: (p: Partial<Preferences>) => void;
  publishInstalled: (items: InstalledPlugin[]) => void;
  setPluginOrder: (previous: string[], next: string[]) => void;
  put: (pluginId: string, item: MediaItem, changes?: { favorite?: boolean; tracking?: boolean; latestLabel?: string }) => Promise<void>;
  authPrompt: { id: string; message: string } | null; clearAuth: () => void;
  updates: UpdateState; refreshUpdates: () => Promise<void>;
  pluginImport: ReturnType<typeof usePluginImport>;
  pluginUpdates: ReturnType<typeof usePluginUpdates>;
  sourceChecks: ReturnType<typeof useSourceChecks>;
}>(null!);
export const useHost = () => useContext(Ctx);
export const libraryKey = (pluginId: string, mediaId: string) => JSON.stringify([pluginId, mediaId]);
export function HostProvider({ children }: { children: React.ReactNode }) {
  const [plugins, setPlugins] = useState<InstalledPlugin[]>([]), [library, setLibrary] = useState<LibraryEntry[]>([]), [error, setError] = useState("");
  const [pluginList, setPluginList] = useState<PluginListState>({ kind: "loading" });
  const [prefs, setPreferences] = useState<Preferences>(readPreferences);
  const [authPrompt, setAuthPrompt] = useState<{ id: string; message: string } | null>(null);
  const [updates, setUpdates] = useState(emptyUpdateState), startup = useRef<Promise<UpdateState> | null>(null), updateBusy = useRef(false);
  const refreshUpdates = useCallback(async () => { setUpdates(await pluginCommand<UpdateState>("updates.state")); }, []);
  useEffect(() => {
    let live = true;
    // StrictMode can subscribe twice; one host startup operation belongs to this app lifetime.
    if (!startup.current) startup.current = pluginCommand<UpdateState>("updates.startup", { requestId: crypto.randomUUID() });
    void startup.current.then(state => { if (live) setUpdates(state); }).catch(e => { if (live) setError(pluginError(e)); });
    const changed = () => { void refreshUpdates().catch(e => setError(pluginError(e))); };
    window.addEventListener("hpp.updates.changed", changed);
    return () => { live = false; window.removeEventListener("hpp.updates.changed", changed); };
  }, [refreshUpdates]);
  useEffect(() => {
    if (!updates.policy.autoInstall || !pendingUpdates(updates).length) return;
    let live = true;
    const tick = async () => {
      if (updateBusy.current) return; updateBusy.current = true;
      try { const state = await tickPluginUpdates(); if (live) setUpdates(state); }
      catch (e) { if (live) setError(pluginError(e)); } finally { updateBusy.current = false; }
    };
    const timer = window.setInterval(() => void tick(), 5000);
    const idle = () => { void tick(); };
    window.addEventListener("hpp.playback.idle", idle);
    return () => { live = false; clearInterval(timer); window.removeEventListener("hpp.playback.idle", idle); };
  }, [updates.policy.autoInstall, updates.items.map(i => `${i.id}:${i.status}:${i.version}`).join("|")]);
  const setPrefs = useCallback((p: Partial<Preferences>) => setPreferences(old => ({ ...old, ...p })), []);
  const setPluginOrder = useCallback((previous: string[], next: string[]) => {
    setPreferences(old => old.order === previous ? { ...old, order: next } : old);
  }, []);
  useEffect(() => { try { localStorage.setItem("hpp.preferences", JSON.stringify(prefs)); } catch { setError("无法保存显示偏好"); } }, [prefs]);
  const refreshLibrary = useCallback(async () => { setLibrary(await pluginCommand<LibraryEntry[]>("library.list")); }, []);
  useEffect(() => {
    const online = () => void syncLibrary(true);
    const updated = (event: Event) => {
      if ("lastSuccessAt" in (event as CustomEvent<LibrarySyncUpdate>).detail) {
        void refreshLibrary().catch(cause => setError(pluginError(cause)));
      }
    };
    window.addEventListener("online", online);
    window.addEventListener(librarySyncEvent, updated);
    return () => {
      window.removeEventListener("online", online);
      window.removeEventListener(librarySyncEvent, updated);
    };
  }, [refreshLibrary]);
  const listGeneration = useRef(0);
  const reload = useCallback(async () => {
    const generation = ++listGeneration.current;
    setPluginList(state => state.kind === "failed" ? { kind: "loading" } : state);
    try {
      const next = await pluginCommand<InstalledPlugin[]>("list");
      if (generation !== listGeneration.current) return;
      setPlugins(next);
      setPluginList({ kind: "ready", refreshError: "" });
      setError("");
    } catch (e) {
      if (generation !== listGeneration.current) return;
      const message = pluginError(e);
      setPluginList(state => state.kind === "ready" ? { kind: "ready", refreshError: message } : { kind: "failed", error: message });
    }
  }, []);
  const publishInstalled = useCallback((items: InstalledPlugin[], removedIds: string[] = []) => {
    if (!items.length && !removedIds.length) return;
    setPlugins(previous => {
      const next = new Map(previous.map(plugin => [plugin.meta.id, plugin]));
      for (const oldId of removedIds) next.delete(oldId);
      for (const plugin of items) next.set(plugin.meta.id, plugin);
      return [...next.values()];
    });
    if (removedIds.length) void refreshLibrary().catch(() => {});
  }, [refreshLibrary]);
  const pluginImport = usePluginImport(publishInstalled, prefs.sourceCheckConcurrency);
  const pluginUpdates = usePluginUpdates(refreshUpdates, reload);
  const sourceChecks = useSourceChecks(setPlugins, prefs.sourceCheckConcurrency, prefs.sourceCheckTimeoutSec, prefs.sourceCheckDefaultQuery, reload);
  const autoCheckTriggered = useRef(false);
  useEffect(() => {
    if (autoCheckTriggered.current || pluginList.kind !== "ready" || prefs.sourceCheckAutoDays <= 0) return;
    const candidates = plugins.filter(canCheckSource);
    if (!candidates.length) return;
    const lastAt = readLastAutoSourceCheckAt();
    if (!lastAt) {
      writeLastAutoSourceCheckAt(Date.now());
      autoCheckTriggered.current = true;
      return;
    }
    const intervalMs = prefs.sourceCheckAutoDays * 24 * 60 * 60 * 1000;
    if (Date.now() - lastAt < intervalMs) return;
    autoCheckTriggered.current = true;
    const timer = window.setTimeout(() => {
      void sourceChecks.run(candidates, { kind: "all" }, undefined, { auto: true });
    }, 5000);
    return () => clearTimeout(timer);
  }, [pluginList.kind, plugins, prefs.sourceCheckAutoDays, sourceChecks]);
  useEffect(() => {
    void reload(); void refreshLibrary().catch(e => setError(pluginError(e)));
    const changed = () => { clearMetadataCache(); void reload(); void refreshLibrary().catch(e => setError(pluginError(e))); };
    const proxyChanged = () => { clearMetadataCache(false); void reload(); };
    window.addEventListener("hpp.changed", changed);
    window.addEventListener("hpp.proxy.changed", proxyChanged);
    return () => {
      window.removeEventListener("hpp.changed", changed);
      window.removeEventListener("hpp.proxy.changed", proxyChanged);
    };
  }, [reload, refreshLibrary]);
  useEffect(() => onPluginAuthFailure(f => { clearMetadataCache(); if (!f.silent) setAuthPrompt(f); }), []);
  useEffect(() => onPluginAuthSuccess(id => { clearMetadataCache(); setAuthPrompt(old => old?.id === id ? null : old); }), []);
  const sources = useMemo(() => plugins.filter(p => p.enabled && p.meta.kind !== "resolver" && ["ready", "unloaded"].includes(p.status) && (prefs.mature || !p.meta.mature)).sort((a,b) => {
    const index = (id: string) => { const n=prefs.order.indexOf(id);return n<0?10000:n; }; return index(a.meta.id)-index(b.meta.id);
  }), [plugins, prefs]);
  const discoverySources = useMemo(() => sources.filter(source => !source.sourceInvalid), [sources]);
  const put = useCallback(async (pluginId: string, item: MediaItem, changes = {}) => { await pluginCommand("library.put", { pluginId, item, ...changes }); await refreshLibrary(); }, [refreshLibrary]);
  const hostError = error || (pluginList.kind === "ready" ? pluginList.refreshError : "");
  return <Ctx.Provider value={{ plugins, sources, discoverySources, library, error: hostError, pluginList, reload, publishInstalled, refreshLibrary, prefs, setPrefs, setPluginOrder, put, authPrompt, clearAuth: () => setAuthPrompt(null), updates, refreshUpdates, pluginImport, pluginUpdates, sourceChecks }}>{children}</Ctx.Provider>;
}
