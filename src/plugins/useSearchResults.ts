import { useCallback, useLayoutEffect, useRef, useState } from "react";
import { pluginError, type InstalledPlugin } from "./client";
import { peekMetadata } from "./metadataCache";
import type { MediaItem, Page } from "./protocol";
import { SearchIndex, type SearchGroup, type SearchHit } from "./searchModel";
import { usePluginRequests } from "./usePluginRequests";

type SearchPagination =
  | { kind: "idle" | "queued" | "loading" }
  | { kind: "failed" | "stopped"; message: string };

export type SearchSourceResult =
  | { kind: "queued" | "loading" }
  | { kind: "failed"; message: string }
  | { kind: "ready"; page: Page<MediaItem>; pagination: SearchPagination };

export type SearchRun = {
  id: number;
  query: string;
  completed: number;
  sources: ReadonlyMap<string, SearchSourceResult>;
  groups: readonly SearchGroup[];
};

type SearchJob = { plugin: InstalledPlugin; retry?: boolean } & (
  | { kind: "first" }
  | { kind: "page"; page: Page<MediaItem>; cursor: string }
);

function dedupePage(
  previous: Page<MediaItem> | undefined,
  page: Page<MediaItem>,
  consumed: Set<string>,
  pluginId: string,
): { page: Page<MediaItem>; pagination: SearchPagination; added: SearchHit[] } {
  const repeated = page.next != null && consumed.has(page.next);
  const items = new Map(previous?.items.map(item => [item.id, item]));
  const added: SearchHit[] = [];
  for (const item of page.items) {
    if (items.has(item.id)) continue;
    items.set(item.id, item);
    added.push({ pluginId, item });
  }
  return {
    page: { ...page, items: [...items.values()], next: repeated ? null : page.next },
    pagination: repeated ? { kind: "stopped", message: REPEATED_CURSOR } : { kind: "idle" },
    added,
  };
}

function rebuildIndex(sources: ReadonlyMap<string, SearchSourceResult>): { index: SearchIndex; groups: readonly SearchGroup[] } {
  const index = new SearchIndex();
  let groups: readonly SearchGroup[] = [];
  for (const [pluginId, source] of sources) {
    if (source.kind !== "ready" || !source.page.items.length) continue;
    groups = index.append(source.page.items.map(item => ({ pluginId, item })));
  }
  return { index, groups };
}

type SearchWork = {
  scopeKey: string;
  run: SearchRun;
  index: SearchIndex;
  plugins: ReadonlyMap<string, InstalledPlugin>;
  filters: Record<string, string[]>;
  filterKey: string;
  queue: SearchJob[];
  completedFirstPages: Set<string>;
  consumed: Map<string, Set<string>>;
};

const SEARCH_CONCURRENCY = 3;
const REPEATED_CURSOR = "来源返回了重复分页游标，已停止继续加载。";

export function useSearchResults(plugins: readonly InstalledPlugin[], scopeKey: string) {
  const request = usePluginRequests();
  const active = useRef<SearchWork | null>(null);
  const inFlight = useRef(0);
  const nextId = useRef(0);
  const [published, setPublished] = useState<{ scopeKey: string; run: SearchRun } | null>(null);

  const clear = useCallback(() => {
    const previous = active.current;
    if (!previous) return;
    previous.queue.length = 0;
    active.current = null;
    request.cancelAll();
    setPublished(null);
  }, [request]);

  useLayoutEffect(clear, [scopeKey, clear]);
  useLayoutEffect(() => () => {
    if (active.current) active.current.queue.length = 0;
    // usePluginRequests cancels the in-flight calls when the view unmounts.
    active.current = null;
  }, []);

  const setSource = (work: SearchWork, pluginId: string, result: SearchSourceResult, groups = work.run.groups) => {
    const sources = new Map(work.run.sources);
    sources.set(pluginId, result);
    work.run = { ...work.run, sources, groups, completed: work.completedFirstPages.size };
    setPublished({ scopeKey: work.scopeKey, run: work.run });
  };

  async function load(work: SearchWork, job: SearchJob) {
    const { plugin } = job;
    const id = plugin.meta.id;
    const previous = job.kind === "page" ? job.page : undefined;
    const cursor = job.kind === "page" ? job.cursor : undefined;
    const runId = work.run.id;
    let result: SearchSourceResult;
    let added: SearchHit[] = [];
    const staleFallback: { current: { page: Page<MediaItem>; pagination: SearchPagination } | null } = { current: null };
    try {
      const page = await request.readSearch<Page<MediaItem>>(plugin, "search.search", {
        query: work.run.query, filters: work.filters, cursor, limit: 40,
      }, {
        refresh: job.retry,
        onCache: (cachedPage, meta) => {
          if (job.kind !== "first" || meta.fresh || active.current?.run.id !== runId) return;
          const consumed = work.consumed.get(id) ?? new Set<string>();
          const preview = dedupePage(previous, cachedPage, consumed, id);
          staleFallback.current = { page: preview.page, pagination: preview.pagination };
          work.completedFirstPages.add(id);
          setSource(work, id, { kind: "ready", ...staleFallback.current }, work.index.append(preview.added));
        },
      });
      const consumed = work.consumed.get(id) ?? new Set<string>();
      if (cursor !== undefined) {
        consumed.add(cursor);
        work.consumed.set(id, consumed);
      }
      const deduped = dedupePage(previous, page, consumed, id);
      added = deduped.added;
      result = { kind: "ready", page: deduped.page, pagination: deduped.pagination };
    } catch (error) {
      const cancelled = typeof error === "object" && error !== null && "code" in error && error.code === "CANCELLED";
      if (cancelled) {
        result = staleFallback.current
          ? { kind: "ready", ...staleFallback.current }
          : { kind: "ready", page: { items: previous?.items ?? [], next: null }, pagination: { kind: "idle" } };
      } else if (staleFallback.current) {
        result = { kind: "ready", ...staleFallback.current };
      } else {
        const message = pluginError(error);
        result = previous ? { kind: "ready", page: previous, pagination: { kind: "failed", message } } : { kind: "failed", message };
      }
    }
    if (active.current?.run.id === runId) {
      if (job.kind === "first") work.completedFirstPages.add(id);
      if (staleFallback.current) {
        const sources = new Map(work.run.sources);
        sources.set(id, result);
        const rebuilt = rebuildIndex(sources);
        work.index = rebuilt.index;
        setSource(work, id, result, rebuilt.groups);
      } else {
        setSource(work, id, result, work.index.append(added));
      }
    }
    inFlight.current--;
    pump();
  }

  function pump() {
    const work = active.current;
    if (!work) return;
    while (inFlight.current < SEARCH_CONCURRENCY) {
      const job = work.queue.shift();
      if (!job) return;
      inFlight.current++;
      setSource(work, job.plugin.meta.id, job.kind === "first" ? { kind: "loading" }
        : { kind: "ready", page: job.page, pagination: { kind: "loading" } });
      void load(work, job);
    }
  }

  const submit = (query: string, filters: Record<string, string[]>) => {
    const term = query.trim();
    if (!term || !plugins.length) return;
    const filterKey = JSON.stringify(filters);
    const previous = active.current;
    if (previous?.scopeKey === scopeKey && previous.run.query === term && previous.filterKey === filterKey
      && previous.run.completed < previous.run.sources.size) return;
    clear();
    const clonedFilters = Object.fromEntries(Object.entries(filters).map(([id, values]) => [id, [...values]]));
    const sources = new Map<string, SearchSourceResult>();
    const queue: SearchJob[] = [];
    const completedFirstPages = new Set<string>();
    const index = new SearchIndex();
    let groups: readonly SearchGroup[] = [];
    for (const plugin of plugins) {
      const cached = peekMetadata<Page<MediaItem>>(plugin, "search.search", {
        query: term, filters: clonedFilters, cursor: undefined, limit: 40,
      });
      if (cached !== undefined) {
        const deduped = dedupePage(undefined, cached, new Set(), plugin.meta.id);
        sources.set(plugin.meta.id, { kind: "ready", page: deduped.page, pagination: deduped.pagination });
        completedFirstPages.add(plugin.meta.id);
        groups = index.append(deduped.added);
      } else {
        sources.set(plugin.meta.id, { kind: "queued" });
        queue.push({ kind: "first", plugin });
      }
    }
    const run: SearchRun = {
      id: ++nextId.current,
      query: term,
      completed: completedFirstPages.size,
      sources,
      groups,
    };
    active.current = {
      scopeKey, run, filterKey, index,
      plugins: new Map(plugins.map(plugin => [plugin.meta.id, plugin])),
      filters: clonedFilters,
      queue,
      completedFirstPages,
      consumed: new Map(),
    };
    setPublished({ scopeKey, run });
    pump();
  };

  const enqueue = (pluginId: string, retry: boolean) => {
    const work = active.current;
    if (!work || work.scopeKey !== scopeKey) return;
    const plugin = work.plugins.get(pluginId);
    const result = work.run.sources.get(pluginId);
    if (!plugin || !result) return;
    if (retry && result.kind === "failed") {
      work.queue.push({ kind: "first", plugin, retry });
      setSource(work, pluginId, { kind: "queued" });
    } else if (result.kind === "ready" && result.pagination.kind === (retry ? "failed" : "idle") && result.page.next != null) {
      work.queue.push({ kind: "page", plugin, page: result.page, cursor: result.page.next, retry });
      setSource(work, pluginId, { ...result, pagination: { kind: "queued" } });
    } else {
      return;
    }
    pump();
  };

  return {
    run: published?.scopeKey === scopeKey ? published.run : null,
    submit,
    more: (id: string) => enqueue(id, false),
    retry: (id: string) => enqueue(id, true),
    clear,
  };
}
