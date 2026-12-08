import { useCallback, useEffect, useRef } from "react";
import { cancelTorrentSelection, pluginCommand, releaseMedia, type InstalledPlugin, type PreparedMedia } from "./client";
import { contentSnapshot, metadataCacheGeneration, peekMetadata, readMetadata, storeMetadata } from './metadataCache';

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
  const read = useCallback(async <T,>(plugin: InstalledPlugin, method: string, args: Record<string, unknown>, refresh = false, preview?: (value: T) => void, saveSnapshot: true | 'home' = true): Promise<T> => {
    const epoch = generation.current;
    if (!mounted.current) throw { code: 'CANCELLED', message: '页面已关闭' };
    if (preview && !refresh && peekMetadata(plugin, method, args) === undefined) {
      const saved = await contentSnapshot<T>(plugin, method, args).catch(() => null);
      if (!mounted.current || generation.current !== epoch) throw { code: 'CANCELLED', message: '请求已取消' };
      if (saved !== null) preview(saved);
    }
    const value = await readMetadata<T>(plugin, method, args, refresh, true, saveSnapshot);
    if (!mounted.current || generation.current !== epoch) throw { code: 'CANCELLED', message: '请求已取消' };
    return value;
  }, []);
  const readSearch = useCallback(async <T,>(plugin: InstalledPlugin, method: string, args: Record<string, unknown>): Promise<T> => {
    const epoch = generation.current;
    const cacheEpoch = metadataCacheGeneration();
    const saved = peekMetadata<T>(plugin, method, args);
    if (saved !== undefined) return saved;
    const value = await request<T>('call', { id: plugin.meta.id, method, args });
    if (mounted.current && generation.current === epoch && metadataCacheGeneration() === cacheEpoch) {
      storeMetadata(plugin, method, args, value);
    }
    return value;
  }, [request]);
  return Object.assign(request, { cancelAll, read, readSearch });
}
