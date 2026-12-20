import { useCallback, useLayoutEffect, useRef, useState } from "react";
import { isMobile } from "../environment";
import { pluginError, type InstalledPlugin } from "./client";
import type { MediaItem, Page } from "./protocol";
import { SearchIndex, type SearchGroup, type SearchHit } from "./searchModel";
import { peekMetadata } from "./metadataCache";
import { usePluginRequests } from "./usePluginRequests";
import { overrideKey, type ClassifiedCategory } from "./categoryTaxonomy";

export type TypeFeedTarget = {
  plugin: InstalledPlugin;
  category: ClassifiedCategory;
};

export type FailedTypeTarget = {
  plugin: InstalledPlugin;
  category: ClassifiedCategory;
  message: string;
};

type TargetState =
  | { kind: "deferred" }
  | { kind: "queued" | "loading" }
  | { kind: "failed"; message: string }
  | { kind: "ready"; page: Page<MediaItem>; pagination: { kind: "idle" | "queued" | "loading" } | { kind: "failed" | "stopped"; message: string } };

type FeedJob = { target: TypeFeedTarget; refresh?: boolean } & (
  | { kind: "first" }
  | { kind: "page"; page: Page<MediaItem>; cursor: string }
);

type FeedWork = {
  id: number;
  scopeKey: string;
  targets: readonly TypeFeedTarget[];
  targetMap: Map<string, TypeFeedTarget>;
  states: Map<string, TargetState>;
  index: SearchIndex;
  groups: readonly SearchGroup[];
  queue: FeedJob[];
  consumed: Map<string, Set<string>>;
  completedFirst: Set<string>;
};

const CONCURRENCY = isMobile ? 2 : 3;
const INITIAL_WAVE_SIZE = isMobile ? 3 : 6;
const NEXT_WAVE_SIZE = isMobile ? 2 : 4;
const PAGE_LIMIT = 24;
const REPEATED_CURSOR = "来源返回了重复分页游标，已停止继续加载。";

function dedupePage(
  previous: Page<MediaItem> | undefined,
  page: Page<MediaItem>,
  consumed: Set<string>,
  pluginId: string,
): {
  page: Page<MediaItem>;
  pagination: { kind: "idle" } | { kind: "stopped"; message: string };
  added: SearchHit[];
} {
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

function rebuildIndex(
  targets: readonly TypeFeedTarget[],
  states: ReadonlyMap<string, TargetState>,
): { index: SearchIndex; groups: readonly SearchGroup[] } {
  const index = new SearchIndex();
  let groups: readonly SearchGroup[] = [];
  for (const target of targets) {
    const key = overrideKey(target.plugin.meta.id, target.category.categoryId);
    const state = states.get(key);
    if (state?.kind !== "ready" || !state.page.items.length) continue;
    groups = index.append(state.page.items.map(item => ({ pluginId: target.plugin.meta.id, item })));
  }
  return { index, groups };
}

export function useTypeFeed({
  targets,
  scopeKey,
  onSamples,
}: {
  targets: readonly TypeFeedTarget[];
  scopeKey: string;
  onSamples?: (categoryKey: string, items: MediaItem[]) => void;
}) {
  const request = usePluginRequests();
  const active = useRef<FeedWork | null>(null);
  const inFlight = useRef(0);
  const nextId = useRef(0);
  const onSamplesRef = useRef(onSamples);
  onSamplesRef.current = onSamples;
  const targetsRef = useRef(targets);
  targetsRef.current = targets;

  const [snapshot, setSnapshot] = useState<{
    scopeKey: string;
    groups: readonly SearchGroup[];
    loadedSources: number;
    totalSources: number;
    busy: boolean;
    loadingMore: boolean;
    hasMore: boolean;
    failedSources: FailedTypeTarget[];
  }>({
    scopeKey: "",
    groups: [],
    loadedSources: 0,
    totalSources: 0,
    busy: false,
    loadingMore: false,
    hasMore: false,
    failedSources: [],
  });

  const publish = useCallback((work: FeedWork) => {
    let anyLoading = false;
    let firstWavePending = false;
    let hasMore = false;
    const failedSources: FailedTypeTarget[] = [];

    for (let i = 0; i < work.targets.length; i++) {
      const target = work.targets[i];
      const key = overrideKey(target.plugin.meta.id, target.category.categoryId);
      const state = work.states.get(key);
      if (!state) continue;
      if (state.kind === "deferred") {
        hasMore = true;
      } else if (state.kind === "queued" || state.kind === "loading") {
        anyLoading = true;
        hasMore = true;
        if (i < INITIAL_WAVE_SIZE) firstWavePending = true;
      } else if (state.kind === "failed") {
        failedSources.push({ plugin: target.plugin, category: target.category, message: state.message });
      } else if (state.kind === "ready") {
        if (state.pagination.kind === "queued" || state.pagination.kind === "loading") {
          anyLoading = true;
          hasMore = true;
        } else if (state.page.next != null) {
          hasMore = true;
        }
        if (state.pagination.kind === "failed") {
          failedSources.push({ plugin: target.plugin, category: target.category, message: state.pagination.message });
        }
      }
    }

    const totalSources = new Set(work.targets.map(t => t.plugin.meta.id)).size;
    const loadedSources = new Set(
      work.targets
        .filter(t => work.completedFirst.has(overrideKey(t.plugin.meta.id, t.category.categoryId)))
        .map(t => t.plugin.meta.id),
    ).size;

    setSnapshot({
      scopeKey: work.scopeKey,
      groups: work.groups,
      loadedSources,
      totalSources,
      busy: work.groups.length === 0 && firstWavePending,
      loadingMore: work.groups.length > 0 && anyLoading,
      hasMore,
      failedSources,
    });
  }, []);

  const loadJob = useCallback(async (work: FeedWork, job: FeedJob) => {
    const { target } = job;
    const plugin = target.plugin;
    const pluginId = plugin.meta.id;
    const categoryId = target.category.categoryId;
    const key = overrideKey(pluginId, categoryId);
    const previous = job.kind === "page" ? job.page : undefined;
    const cursor = job.kind === "page" ? job.cursor : undefined;
    let nextState: TargetState;
    let added: SearchHit[] = [];
    const staleFallback: {
      current: {
        page: Page<MediaItem>;
        pagination: { kind: "idle" } | { kind: "stopped"; message: string };
      } | null;
    } = { current: null };

    try {
      const page = await request.read<Page<MediaItem>>(
        plugin,
        "catalog.list",
        { categoryId, cursor, limit: PAGE_LIMIT },
        Boolean(job.refresh),
        (cached, meta) => {
          if (job.kind !== "first" || meta.fresh || active.current?.id !== work.id) return;
          const consumed = work.consumed.get(key) ?? new Set<string>();
          const preview = dedupePage(previous, cached, consumed, pluginId);
          staleFallback.current = { page: preview.page, pagination: preview.pagination };
          work.states.set(key, { kind: "ready", page: preview.page, pagination: preview.pagination });
          work.completedFirst.add(key);
          work.groups = work.index.append(preview.added);
          if (cached.items.length) onSamplesRef.current?.(key, cached.items);
          publish(work);
        },
      );
      if (active.current?.id !== work.id) return;
      const consumed = work.consumed.get(key) ?? new Set<string>();
      if (cursor !== undefined) {
        consumed.add(cursor);
        work.consumed.set(key, consumed);
      }
      const deduped = dedupePage(previous, page, consumed, pluginId);
      added = deduped.added;
      nextState = { kind: "ready", page: deduped.page, pagination: deduped.pagination };
      if (job.kind === "first" && page.items.length) {
        onSamplesRef.current?.(key, page.items);
      }
    } catch (error) {
      const cancelled = (error as { code?: string } | null)?.code === "CANCELLED";
      if (cancelled) {
        nextState = staleFallback.current
          ? { kind: "ready", ...staleFallback.current }
          : { kind: "ready", page: { items: previous?.items ?? [], next: null }, pagination: { kind: "idle" } };
      } else if (staleFallback.current) {
        nextState = { kind: "ready", ...staleFallback.current };
      } else {
        const message = pluginError(error);
        nextState = previous
          ? { kind: "ready", page: previous, pagination: { kind: "failed", message } }
          : { kind: "failed", message };
      }
    } finally {
      inFlight.current = Math.max(0, inFlight.current - 1);
    }

    if (active.current?.id === work.id) {
      if (job.kind === "first") work.completedFirst.add(key);
      work.states.set(key, nextState);
      if (staleFallback.current) {
        const rebuilt = rebuildIndex(work.targets, work.states);
        work.index = rebuilt.index;
        work.groups = rebuilt.groups;
      } else if (added.length) {
        work.groups = work.index.append(added);
      }
      publish(work);
      pump(work);
    }
  }, [publish, request]);

  function pump(work: FeedWork) {
    if (active.current?.id !== work.id) return;
    while (inFlight.current < CONCURRENCY) {
      const job = work.queue.shift();
      if (!job) return;
      const key = overrideKey(job.target.plugin.meta.id, job.target.category.categoryId);
      inFlight.current++;
      work.states.set(
        key,
        job.kind === "first"
          ? { kind: "loading" }
          : { kind: "ready", page: job.page, pagination: { kind: "loading" } },
      );
      publish(work);
      void loadJob(work, job);
    }
  }

  const startWork = useCallback((nextTargets: readonly TypeFeedTarget[], key: string, forceRefresh = false) => {
    if (active.current) active.current.queue.length = 0;
    request.cancelAll();
    inFlight.current = 0;

    const targetMap = new Map<string, TypeFeedTarget>();
    const states = new Map<string, TargetState>();
    const queue: FeedJob[] = [];
    const index = new SearchIndex();
    const completedFirst = new Set<string>();
    let groups: readonly SearchGroup[] = [];

    nextTargets.forEach((target, idx) => {
      const targetKey = overrideKey(target.plugin.meta.id, target.category.categoryId);
      if (targetMap.has(targetKey)) return;
      targetMap.set(targetKey, target);
      if (idx < INITIAL_WAVE_SIZE) {
        const cached = !forceRefresh
          ? peekMetadata<Page<MediaItem>>(target.plugin, "catalog.list", {
              categoryId: target.category.categoryId,
              cursor: undefined,
              limit: PAGE_LIMIT,
            })
          : undefined;
        if (cached !== undefined) {
          const deduped = dedupePage(undefined, cached, new Set<string>(), target.plugin.meta.id);
          states.set(targetKey, { kind: "ready", page: deduped.page, pagination: deduped.pagination });
          completedFirst.add(targetKey);
          if (deduped.added.length) groups = index.append(deduped.added);
          if (cached.items.length) onSamplesRef.current?.(targetKey, cached.items);
        } else {
          states.set(targetKey, { kind: "queued" });
          queue.push({ kind: "first", target, refresh: forceRefresh });
        }
      } else {
        states.set(targetKey, { kind: "deferred" });
      }
    });

    const work: FeedWork = {
      id: ++nextId.current,
      scopeKey: key,
      targets: [...targetMap.values()],
      targetMap,
      states,
      index,
      groups,
      queue,
      consumed: new Map(),
      completedFirst,
    };
    active.current = work;
    publish(work);
    pump(work);
  }, [publish, request]);

  useLayoutEffect(() => {
    startWork(targetsRef.current, scopeKey, false);
    return () => {
      if (active.current) active.current.queue.length = 0;
      active.current = null;
      inFlight.current = 0;
      request.cancelAll();
    };
  }, [scopeKey, request, startWork]);

  const loadMore = useCallback(() => {
    const work = active.current;
    if (!work || work.scopeKey !== scopeKey) return;

    const deferred = work.targets.filter(t => work.states.get(overrideKey(t.plugin.meta.id, t.category.categoryId))?.kind === "deferred");
    if (deferred.length > 0) {
      for (const target of deferred.slice(0, NEXT_WAVE_SIZE)) {
        const key = overrideKey(target.plugin.meta.id, target.category.categoryId);
        work.states.set(key, { kind: "queued" });
        work.queue.push({ kind: "first", target });
      }
      publish(work);
      pump(work);
      return;
    }

    let scheduled = 0;
    for (const target of work.targets) {
      if (scheduled >= NEXT_WAVE_SIZE) break;
      const key = overrideKey(target.plugin.meta.id, target.category.categoryId);
      const state = work.states.get(key);
      if (state?.kind === "ready" && state.pagination.kind === "idle" && state.page.next != null) {
        work.states.set(key, { ...state, pagination: { kind: "queued" } });
        work.queue.push({ kind: "page", target, page: state.page, cursor: state.page.next });
        scheduled++;
      }
    }
    if (scheduled > 0) {
      publish(work);
      pump(work);
    }
  }, [publish, scopeKey]);

  const retrySource = useCallback((pluginId: string, categoryId?: string) => {
    const work = active.current;
    if (!work || work.scopeKey !== scopeKey) return;
    let enqueued = false;
    for (const target of work.targets) {
      if (target.plugin.meta.id !== pluginId) continue;
      if (categoryId !== undefined && target.category.categoryId !== categoryId) continue;
      const key = overrideKey(pluginId, target.category.categoryId);
      const state = work.states.get(key);
      if (state?.kind === "failed") {
        work.states.set(key, { kind: "queued" });
        work.queue.push({ kind: "first", target, refresh: true });
        enqueued = true;
      } else if (state?.kind === "ready" && state.pagination.kind === "failed" && state.page.next != null) {
        work.states.set(key, { ...state, pagination: { kind: "queued" } });
        work.queue.push({ kind: "page", target, page: state.page, cursor: state.page.next, refresh: true });
        enqueued = true;
      }
    }
    if (enqueued) {
      publish(work);
      pump(work);
    }
  }, [publish, scopeKey]);

  const refresh = useCallback(() => {
    startWork(targetsRef.current, scopeKey, true);
  }, [scopeKey, startWork]);

  const current = snapshot.scopeKey === scopeKey;
  return {
    groups: current ? snapshot.groups : [],
    loadedSources: current ? snapshot.loadedSources : 0,
    totalSources: current ? snapshot.totalSources : 0,
    busy: current ? snapshot.busy : false,
    loadingMore: current ? snapshot.loadingMore : false,
    hasMore: current ? snapshot.hasMore : false,
    failedSources: current ? snapshot.failedSources : [],
    loadMore,
    retrySource,
    refresh,
  };
}
