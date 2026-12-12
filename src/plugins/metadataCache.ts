import { pluginCommand, type InstalledPlugin } from './client';

// Only provider metadata is cached. Playback URLs and sessions are always resolved live.
const MAX_BYTES = 32 * 1024 * 1024;
const methods = new Set(['media.getDetail', 'media.listEpisodes', 'catalog.getCategories', 'catalog.getFilters', 'catalog.list', 'home.getSections', 'home.listSection', 'feed.list']);
type Entry = { bytes: number; value?: unknown; pending?: Promise<unknown>; requestId?: string };
const entries = new Map<string, Entry>();
let usedBytes = 0;
let generation = 0;
export const metadataCacheGeneration = () => generation;
function key(plugin: InstalledPlugin, method: string, args: Record<string, unknown>) {
  return JSON.stringify([plugin.meta.id, plugin.revision, plugin.endpoint?.url, method, args]);
}
function estimateBytes(id: string, value: unknown): number {
  if (value === undefined) return 0;
  const encoded = JSON.stringify(value);
  return (id.length + (encoded?.length ?? 0)) * 2;
}
function trim() {
  if (usedBytes <= MAX_BYTES) return;
  for (const [id, entry] of entries) {
    if (usedBytes <= MAX_BYTES) break;
    if (entry.pending) continue;
    usedBytes -= entry.bytes;
    entries.delete(id);
  }
}
export function clearMetadataCache(cancelPending = true) {
  generation++;
  if (cancelPending) {
    for (const entry of entries.values()) if (entry.requestId) void pluginCommand('cancel', { requestId: entry.requestId }).catch(() => {});
  }
  entries.clear();
  usedBytes = 0;
}
const clearEvent = 'hpp.cache.content.cleared';
if (typeof window !== 'undefined') window.addEventListener('storage', event => { if (event.key === clearEvent) clearMetadataCache(); });
export function notifyContentCacheCleared() {
  clearMetadataCache();
  localStorage.setItem(clearEvent, crypto.randomUUID());
}
export type ContentSnapshotHit<T> = { value: T; fresh: boolean };
export async function contentSnapshot<T>(plugin: InstalledPlugin, method: string, args: Record<string, unknown> | 'home'): Promise<T | null> {
  return pluginCommand<T | null>('content.snapshot', { id: plugin.meta.id, method, args });
}
export async function contentSnapshotWithMeta<T>(plugin: InstalledPlugin, method: string, args: Record<string, unknown> | 'home'): Promise<ContentSnapshotHit<T> | null> {
  return pluginCommand<ContentSnapshotHit<T> | null>('content.snapshot', { id: plugin.meta.id, method, args, withMeta: true });
}
export function peekMetadata<T>(plugin: InstalledPlugin, method: string, args: Record<string, unknown>): T | undefined {
  const id = key(plugin, method, args), entry = entries.get(id);
  if (!entry || entry.value === undefined) return undefined;
  entries.delete(id); entries.set(id, entry);
  return entry.value as T;
}
export function storeMetadata(plugin: InstalledPlugin, method: string, args: Record<string, unknown>, value: unknown, keepAge = false) {
  const id = key(plugin, method, args);
  const previous = entries.get(id);
  if (keepAge && (!previous || previous.pending)) return;
  const bytes = estimateBytes(id, value);
  if (previous) {
    usedBytes -= previous.bytes;
    entries.delete(id);
  }
  if (bytes > MAX_BYTES) return;
  entries.set(id, { value, bytes });
  usedBytes += bytes;
  trim();
}
export async function readMetadata<T>(plugin: InstalledPlugin, method: string, args: Record<string, unknown>, refresh = false, notifyAuth = true, saveSnapshot: true | 'home' = true): Promise<T> {
  if (!methods.has(method)) throw new Error('This method cannot be cached: ' + method);
  const id = key(plugin, method, args);
  if (!refresh) {
    const value = peekMetadata<T>(plugin, method, args);
    if (value !== undefined) return value;
    const pending = entries.get(id)?.pending;
    if (pending) return pending as Promise<T>;
  }
  const previous = entries.get(id);
  const entry: Entry = { value: previous?.value, bytes: previous?.bytes ?? 0, requestId: crypto.randomUUID() };
  if (previous) entries.delete(id);
  entries.set(id, entry);
  // A shared read survives route changes; its result may only update a live consumer.
  entry.pending = pluginCommand<T>('call', { id: plugin.meta.id, method, args, requestId: entry.requestId, saveSnapshot, refreshHttp: refresh }, { notifyAuth }).then(value => {
    if (entries.get(id) === entry) {
      const bytes = estimateBytes(id, value);
      usedBytes -= entry.bytes;
      delete entry.pending;
      delete entry.requestId;
      entries.delete(id);
      if (bytes <= MAX_BYTES) {
        entry.value = value;
        entry.bytes = bytes;
        entries.set(id, entry);
        usedBytes += bytes;
        trim();
      }
    }
    return value;
  }, error => {
    if (entries.get(id) === entry) {
      delete entry.pending;
      delete entry.requestId;
      if (entry.value === undefined) entries.delete(id);
    }
    throw error;
  });
  return entry.pending as Promise<T>;
}
