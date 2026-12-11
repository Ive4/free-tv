import { useCallback, useEffect, useRef } from "react";
import { cancelTorrentSelection, pluginCommand, releaseMedia, type InstalledPlugin, type PreparedMedia } from "./client";
import { contentSnapshotWithMeta, metadataCacheGeneration, peekMetadata, readMetadata, storeMetadata } from './metadataCache';

export type CacheReadMeta = { fresh: boolean; source: 'memory' | 'disk' };

/** Own requests for the lifetime of a view, including requests omitting ctx.signal. */
export function usePluginRequests() {
  const mounted = useRef(true), pending = useRef(new Set<string>()), generation = useRef(0);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      generation.current++;
      for (const requestId of pending.current) void pluginCommand("cancel", { requestId }).catch(() => {});
    };
  }, []);
  const cancelAll = useCallback(() => {
    generation.current++;
    for (const requestId of pending.current) void pluginCommand("cancel", { requestId }).catch(() => {});
  }, []);
  const request = useCallback(async <T,>(action: string, params: Record<string, unknown> = {}, requestId: string = crypto.randomUUID()): Promise<T> => {
    if (!mounted.current) throw { code: "CANCELLED", message: "页面已关闭" };
    pending.current.add(requestId);
    const epoch = generation.current;
    try {
      const result = await pluginCommand<T>(action, { ...params, requestId });
      if (!mounted.current) {
        if (action !== 'media.refresh' && result && typeof result === "object" && "sessionId" in result) releaseMedia(String(result.sessionId));
        const preview = action === "distribution.preview" ? result : action === "updates.check" ? (result as { preview?: unknown })?.preview : null;
        if (preview && typeof preview === "object" && "token" in preview) {
          void pluginCommand("distribution.discard", { token: String(preview.token) }).catch(() => {});
        }
        throw { code: "CANCELLED", message: "页面已关闭" };
      }
      return result;
    } catch (error) {
      if (!mounted.current || generation.current !== epoch) {
        const choices = (error as { playbackChoices?: PreparedMedia["choices"] } | null)?.playbackChoices;
        if (choices?.torrentFiles) cancelTorrentSelection(choices.torrentFiles.requestId);
      }
      throw error;
    } finally { pending.current.delete(requestId); }
  }, []);
  const read = useCallback(async <T,>(
    plugin: InstalledPlugin,
    method: string,
    args: Record<string, unknown>,
    refresh = false,
    preview?: (value: T, meta: CacheReadMeta) => void,
    saveSnapshot: true | 'home' = true,
  ): Promise<T> => {
    const epoch = generation.current;
    if (!mounted.current) throw { code: 'CANCELLED', message: '页面已关闭' };
    if (!refresh) {
      const cached = peekMetadata<T>(plugin, method, args);
      if (cached !== undefined) {
        preview?.(cached, { fresh: true, source: 'memory' });
        return cached;
      }
      const cacheEpoch = metadataCacheGeneration();
      const saved = await contentSnapshotWithMeta<T>(plugin, method, args).catch(() => null);
      if (!mounted.current || generation.current !== epoch) throw { code: 'CANCELLED', message: '请求已取消' };
      if (saved !== null) {
        if (saved.fresh) {
          if (metadataCacheGeneration() === cacheEpoch) storeMetadata(plugin, method, args, saved.value);
          preview?.(saved.value, { fresh: true, source: 'disk' });
          return saved.value;
        }
        preview?.(saved.value, { fresh: false, source: 'disk' });
      }
    }
    const value = await readMetadata<T>(plugin, method, args, refresh, true, saveSnapshot);
    if (!mounted.current || generation.current !== epoch) throw { code: 'CANCELLED', message: '请求已取消' };
    return value;
  }, []);
  const readSearch = useCallback(async <T,>(
    plugin: InstalledPlugin,
    method: string,
    args: Record<string, unknown>,
    options?: { refresh?: boolean; onCache?: (value: T, meta: CacheReadMeta) => void; saveSnapshot?: boolean },
  ): Promise<T> => {
    const epoch = generation.current;
    if (!mounted.current) throw { code: 'CANCELLED', message: '页面已关闭' };
    const refresh = !!options?.refresh;
    const persist = options?.saveSnapshot ?? (
      method === 'search.trending' || method === 'search.getFilters'
      || (method === 'search.search' && args.cursor === undefined)
    );
    if (!refresh) {
      const saved = peekMetadata<T>(plugin, method, args);
      if (saved !== undefined) {
        options?.onCache?.(saved, { fresh: true, source: 'memory' });
        return saved;
      }
      if (persist) {
        const cacheEpoch = metadataCacheGeneration();
        const disk = await contentSnapshotWithMeta<T>(plugin, method, args).catch(() => null);
        if (!mounted.current || generation.current !== epoch) throw { code: 'CANCELLED', message: '请求已取消' };
        if (disk !== null) {
          if (disk.fresh) {
            if (metadataCacheGeneration() === cacheEpoch) storeMetadata(plugin, method, args, disk.value);
            options?.onCache?.(disk.value, { fresh: true, source: 'disk' });
            return disk.value;
          }
          options?.onCache?.(disk.value, { fresh: false, source: 'disk' });
        }
      }
    }
    const cacheEpoch = metadataCacheGeneration();
    const value = await request<T>('call', {
      id: plugin.meta.id,
      method,
      args,
      ...(persist ? { saveSnapshot: true } : {}),
      ...(refresh ? { refreshHttp: true } : {}),
    });
    if (mounted.current && generation.current === epoch && metadataCacheGeneration() === cacheEpoch) {
      storeMetadata(plugin, method, args, value);
    }
    return value;
  }, [request]);
  return Object.assign(request, { cancelAll, read, readSearch });
}
