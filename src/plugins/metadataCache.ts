import { pluginCommand, type InstalledPlugin } from './client';

// Only provider metadata is cached. Playback URLs and sessions are always resolved live.
const LIMIT = 256;
const methods = new Set(['media.getDetail', 'media.listEpisodes', 'catalog.getCategories', 'catalog.getFilters', 'catalog.list', 'home.getSections', 'home.listSection', 'feed.list']);
const lifetime = (method: string) =>
  method === 'catalog.getCategories' || method === 'catalog.getFilters' ? 15 * 60_000
  : method === 'search.trending' || method === 'search.getFilters' ? 10 * 60_000
  : method === 'catalog.list' || method.startsWith('home.') || method === 'feed.list' ? 3 * 60_000
  : method === 'search.suggest' ? 60_000
  : 5 * 60_000;
type Entry = { expires: number; value?: unknown; pending?: Promise<unknown>; requestId?: string };
const entries = new Map<string, Entry>();
let generation = 0;
export const metadataCacheGeneration = () => generation;
function key(plugin: InstalledPlugin, method: string, args: Record<string, unknown>) {
  return JSON.stringify([plugin.meta.id, plugin.revision, plugin.endpoint?.url, method, args]);
}
function trim() {
  while (entries.size > LIMIT) {
    const id = entries.keys().next().value!, entry = entries.get(id)!;
    if (entry.requestId) void pluginCommand('cancel', { requestId: entry.requestId }).catch(() => {});
    entries.delete(id);
  }
}
export function clearMetadataCache(cancelPending = true) {
  generation++;
  if (cancelPending) {
    for (const entry of entries.values()) if (entry.requestId) void pluginCommand('cancel', { requestId: entry.requestId }).catch(() => {});
  }
  entries.clear();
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
  if (!entry || entry.expires <= Date.now()) return undefined;
  entries.delete(id); entries.set(id, entry);
  return entry.value as T | undefined;
}
export function storeMetadata(plugin: InstalledPlugin, method: string, args: Record<string, unknown>, value: unknown, keepAge = false) {
  const id = key(plugin, method, args);
  const previous = entries.get(id);
  if (keepAge && (!previous || previous.pending)) return;
  const expires = keepAge && previous ? previous.expires : Date.now() + lifetime(method);
  entries.delete(id); entries.set(id, { value, expires }); trim();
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
  const entry: Entry = { value: previous?.value, expires: previous?.expires ?? 0, requestId: crypto.randomUUID() };
  // A shared read survives route changes; its result may only update a live consumer.
  entry.pending = pluginCommand<T>('call', { id: plugin.meta.id, method, args, requestId: entry.requestId, saveSnapshot, refreshHttp: refresh }, { notifyAuth }).then(value => {
    if (entries.get(id) === entry) { entry.value = value; entry.expires = Date.now() + lifetime(method); delete entry.pending; delete entry.requestId; }
    return value;
  }, error => {
    if (entries.get(id) === entry) { delete entry.pending; delete entry.requestId; }
    throw error;
  });
  entries.set(id, entry); trim();
  return entry.pending as Promise<T>;
}
