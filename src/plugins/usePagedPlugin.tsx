import { useEffect, useRef, useState } from "react";
import { Button } from "../components/ui";
import type { Page } from "./protocol";
import { pluginError, type InstalledPlugin } from "./client";
import { peekMetadata } from "./metadataCache";
import { usePluginRequests } from "./usePluginRequests";

const CACHEABLE_PAGED = new Set(['catalog.list', 'home.getSections', 'home.listSection', 'feed.list']);

/** Append by opaque ID; consumed cursors belong to one query, including under StrictMode. */
export function usePagedPlugin<T extends { id: string }>({ plugin, method, args = {}, limit = 40, enabled = true }: {
  plugin: InstalledPlugin; method: string; args?: Record<string, unknown>; limit?: number; enabled?: boolean;
}) {
  const request = usePluginRequests(), epoch = useRef(0), lock = useRef(false), consumed = useRef(new Set<string>());
  const cacheable = CACHEABLE_PAGED.has(method);
  const initial = enabled && cacheable ? peekMetadata<Page<T>>(plugin, method, { ...args, cursor: undefined, limit }) ?? null : null;
  const current = useRef<Page<T> | null>(initial), failed = useRef<string | undefined>(undefined);
  const [page, setPage] = useState<Page<T> | null>(initial), [busy, setBusy] = useState(enabled && !initial), [error, setError] = useState(""), [warning, setWarning] = useState("");
  const key = JSON.stringify([plugin.meta.id, plugin.revision, method, args, limit, enabled]);
  const load = async (cursor?: string, refresh = false) => {
    if (!enabled || lock.current || cursor !== undefined && consumed.current.has(cursor)) return;
    lock.current = true; const n = epoch.current;
    failed.current = cursor; if (cursor !== undefined || refresh || !current.current) setBusy(true);
    setError(""); setWarning("");
    try {
      const result = cacheable
        ? await request.read<Page<T>>(plugin, method, { ...args, cursor, limit }, refresh,
          cursor === undefined ? saved => { if (n === epoch.current && (!current.current || !saved.next)) setPage({ ...saved, next: null }); } : undefined)
        : await request<Page<T>>("call", { id: plugin.meta.id, method, args: { ...args, cursor, limit } });
      if (n !== epoch.current) return;
      if (cursor === undefined) consumed.current.clear(); else consumed.current.add(cursor);
      const oldItems = cursor === undefined ? [] : current.current?.items || [], ids = new Set(oldItems.map(i => i.id));
      const items = [...oldItems, ...result.items.filter(item => { if (ids.has(item.id)) return false; ids.add(item.id); return true; })];
      const repeated = result.next !== undefined && result.next !== null && consumed.current.has(result.next);
      if (repeated) setWarning("来源返回了重复分页游标，已停止继续加载。");
      current.current = { ...result, items, next: repeated ? null : result.next }; setPage(current.current);
    } catch (e) { if (n === epoch.current && (e as { code?: string }).code !== "CANCELLED") setError(pluginError(e)); }
    finally { if (n === epoch.current) { lock.current = false; setBusy(false); } }
  };
  useEffect(() => {
    epoch.current++; lock.current = false; consumed.current.clear();
    const cached = enabled && cacheable ? peekMetadata<Page<T>>(plugin, method, { ...args, cursor: undefined, limit }) ?? null : null;
    current.current = cached;
    setPage(cached); setError(""); setWarning(""); setBusy(enabled && !cached);
    if (enabled) void load();
    return () => { epoch.current++; lock.current = false; request.cancelAll(); };
  }, [key, request]);
  const more = () => {
    const next = current.current?.next;
    if (next != null) void load(next);
  };
  return { page, busy, error, warning, refresh: () => load(undefined, true), retry: () => load(failed.current, true), more };
}

export function PageLoadMore({ next, busy, error, more, label = "加载更多", auto = true }: {
  next?: string | null; busy: boolean; error: string; more: () => void; label?: string; auto?: boolean;
}) {
  const sentinel = useRef<HTMLDivElement>(null), latest = useRef(more); latest.current = more;
  useEffect(() => {
    const node = sentinel.current;
    if (!auto || !node || next == null || busy || error) return;
    const observer = new IntersectionObserver(entries => {
      if (entries.some(entry => entry.isIntersecting)) latest.current();
    }, { root: node.closest(".hpp-scroll"), rootMargin: "0px 0px 120px 0px" });
    observer.observe(node); return () => observer.disconnect();
  }, [next, busy, error, auto]);
  const hasNext = next != null;
  return <><div ref={sentinel} className="hpp-page-sentinel" aria-hidden="true"/><Button size="sm" className="hpp-more" loading={busy} disabled={!hasNext} onClick={more}>{busy ? "正在加载…" : hasNext ? label : "没有更多内容"}</Button></>;
}
