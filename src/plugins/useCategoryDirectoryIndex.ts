import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { isMobile } from "../environment";
import { pluginError, type InstalledPlugin } from "./client";
import type { Category } from "./protocol";
import { contentSnapshotWithMeta, metadataCacheGeneration, peekMetadata, readMetadata, storeMetadata } from "./metadataCache";
import { usePluginRequests } from "./usePluginRequests";
import {
  classifyPluginCategories,
  overrideKey,
  rankPluginsForType,
  VIDEO_CATEGORY_TYPES,
  type CategoryOverrideMap,
  type ClassifiedCategory,
  type VideoCategoryType,
} from "./categoryTaxonomy";

export interface TypeBucket {
  type: VideoCategoryType;
  label: string;
  categories: ClassifiedCategory[];
  plugins: InstalledPlugin[];
  subTags: string[];
  livePlugins: InstalledPlugin[];
  feedPlugins: InstalledPlugin[];
  articlePlugins: InstalledPlugin[];
}

type TreeEntry = { revision: string; categories: Category[] };

export function useCategoryDirectoryIndex({
  plugins,
  mature,
  concurrency,
  order,
  overrides,
  sampleRefinements,
}: {
  plugins: readonly InstalledPlugin[];
  mature: boolean;
  concurrency: number;
  order: readonly string[];
  overrides: CategoryOverrideMap;
  sampleRefinements?: ReadonlyMap<string, VideoCategoryType>;
}) {
  const scanRequest = usePluginRequests();
  const [trees, setTrees] = useState<Record<string, TreeEntry>>(() => {
    const initial: Record<string, TreeEntry> = {};
    for (const plugin of plugins) {
      if (!plugin.methods.includes("catalog.getCategories")) continue;
      const l1 = peekMetadata<Category[]>(plugin, "catalog.getCategories", {});
      if (l1 !== undefined) {
        initial[plugin.meta.id] = { revision: plugin.revision, categories: l1 };
      }
    }
    return initial;
  });
  const [scanErrors, setScanErrors] = useState<Record<string, string>>({});
  const [scanning, setScanning] = useState(false);
  const [scanProgress, setScanProgress] = useState({ done: 0, total: 0 });
  const [hydratedSig, setHydratedSig] = useState("");

  const treesRef = useRef(trees);
  treesRef.current = trees;
  const hydrateEpoch = useRef(0);
  const scanEpoch = useRef(0);
  const autoScannedSig = useRef("");
  const ensureInFlight = useRef(new Map<string, Promise<void>>());

  const rankedPlugins = useMemo(() => rankPluginsForType(plugins, order), [plugins, order]);
  const catalogPlugins = useMemo(
    () => rankedPlugins.filter(p => p.methods.includes("catalog.getCategories")),
    [rankedPlugins],
  );
  const catalogSig = useMemo(
    () => catalogPlugins.map(p => `${p.meta.id}:${p.revision}`).join("|"),
    [catalogPlugins],
  );

  const runScan = useCallback(async (targets: readonly InstalledPlugin[], forceRefresh: boolean) => {
    if (!targets.length) return;
    scanEpoch.current++;
    scanRequest.cancelAll();
    const epoch = scanEpoch.current;
    const workerLimit = Math.min(Math.max(1, concurrency || 8), isMobile ? 2 : 6);
    const queue = [...targets];
    let done = 0;
    const total = queue.length;
    let pendingTrees: Record<string, TreeEntry> = {};
    let pendingCount = 0;
    const flushTrees = () => {
      if (!pendingCount) return;
      const batch = pendingTrees;
      pendingTrees = {};
      pendingCount = 0;
      setTrees(prev => ({ ...prev, ...batch }));
    };

    setScanning(true);
    setScanProgress({ done: 0, total });

    const runWorker = async () => {
      while (epoch === scanEpoch.current) {
        const plugin = queue.shift();
        if (!plugin) return;
        try {
          const categories = await scanRequest.read<Category[]>(
            plugin,
            "catalog.getCategories",
            {},
            forceRefresh,
          );
          if (epoch !== scanEpoch.current) return;
          pendingTrees[plugin.meta.id] = { revision: plugin.revision, categories };
          pendingCount++;
          if (pendingCount >= 4) flushTrees();
          setScanErrors(prev => {
            if (!(plugin.meta.id in prev)) return prev;
            const next = { ...prev };
            delete next[plugin.meta.id];
            return next;
          });
        } catch (error) {
          if (epoch !== scanEpoch.current) return;
          const code = (error as { code?: string } | null)?.code;
          if (code !== "CANCELLED") {
            setScanErrors(prev => ({ ...prev, [plugin.meta.id]: pluginError(error) }));
          }
        } finally {
          if (epoch === scanEpoch.current) {
            done++;
            setScanProgress({ done, total });
          }
        }
      }
    };

    const workerCount = Math.min(workerLimit, queue.length);
    await Promise.all(Array.from({ length: workerCount }, () => runWorker()));
    if (epoch === scanEpoch.current) {
      flushTrees();
      setScanning(false);
    }
  }, [concurrency, scanRequest]);

  const cancelScan = useCallback(() => {
    scanEpoch.current++;
    scanRequest.cancelAll();
    setScanning(false);
  }, [scanRequest]);

  useEffect(() => () => {
    hydrateEpoch.current++;
    scanEpoch.current++;
  }, []);

  useEffect(() => {
    const epoch = ++hydrateEpoch.current;
    let live = true;

    if (!catalogPlugins.length) {
      setHydratedSig(catalogSig);
      return;
    }

    const immediate: Record<string, TreeEntry> = {};
    const needDisk: InstalledPlugin[] = [];
    for (const plugin of catalogPlugins) {
      const existing = treesRef.current[plugin.meta.id];
      if (existing && existing.revision === plugin.revision) {
        immediate[plugin.meta.id] = existing;
        continue;
      }
      const l1 = peekMetadata<Category[]>(plugin, "catalog.getCategories", {});
      if (l1 !== undefined) {
        immediate[plugin.meta.id] = { revision: plugin.revision, categories: l1 };
      } else {
        needDisk.push(plugin);
      }
    }

    if (Object.keys(immediate).length) {
      setTrees(prev => ({ ...prev, ...immediate }));
    }

    if (!needDisk.length) {
      setHydratedSig(catalogSig);
      return;
    }

    const cacheEpoch = metadataCacheGeneration();
    const snapshotQueue = [...needDisk];
    const results: { plugin: InstalledPlugin; hit: Awaited<ReturnType<typeof contentSnapshotWithMeta<Category[]>>> | null }[] = [];
    const hydrateWorker = async () => {
      while (live && epoch === hydrateEpoch.current) {
        const plugin = snapshotQueue.shift();
        if (!plugin) return;
        const hit = await contentSnapshotWithMeta<Category[]>(plugin, "catalog.getCategories", {}).catch(() => null);
        results.push({ plugin, hit });
      }
    };
    void Promise.all(
      Array.from({ length: Math.min(6, snapshotQueue.length) }, hydrateWorker),
    ).then(() => {
      if (!live || epoch !== hydrateEpoch.current) return;
      const diskUpdates: Record<string, TreeEntry> = {};
      for (const { plugin, hit } of results) {
        if (!hit) continue;
        diskUpdates[plugin.meta.id] = { revision: plugin.revision, categories: hit.value };
        if (hit.fresh && metadataCacheGeneration() === cacheEpoch) {
          storeMetadata(plugin, "catalog.getCategories", {}, hit.value);
        }
      }
      if (Object.keys(diskUpdates).length) {
        setTrees(prev => ({ ...prev, ...diskUpdates }));
      }
      setHydratedSig(catalogSig);

      const merged = { ...treesRef.current, ...immediate, ...diskUpdates };
      const indexedCount = catalogPlugins.filter(p => merged[p.meta.id]?.revision === p.revision).length;
      const unindexed = catalogPlugins.filter(p => merged[p.meta.id]?.revision !== p.revision);
      const initialBudget = Math.max(0, (isMobile ? 4 : 8) - indexedCount);
      if (initialBudget > 0 && unindexed.length > 0 && autoScannedSig.current !== catalogSig) {
        autoScannedSig.current = catalogSig;
        void runScan(unindexed.slice(0, initialBudget), false);
      }
    });

    return () => {
      live = false;
    };
  }, [catalogSig, catalogPlugins, runScan]);

  const unindexedPlugins = useMemo(
    () => catalogPlugins.filter(p => trees[p.meta.id]?.revision !== p.revision),
    [catalogPlugins, trees],
  );

  const scanMissing = useCallback(() => {
    if (unindexedPlugins.length) void runScan(unindexedPlugins, false);
  }, [unindexedPlugins, runScan]);

  const rescanAll = useCallback(() => {
    if (catalogPlugins.length) void runScan(catalogPlugins, true);
  }, [catalogPlugins, runScan]);

  const catalogSigRef = useRef(catalogSig);
  catalogSigRef.current = catalogSig;

  const ensurePlugin = useCallback(async (pluginId: string) => {
    const plugin = catalogPlugins.find(p => p.meta.id === pluginId);
    if (!plugin) return;
    if (treesRef.current[plugin.meta.id]?.revision === plugin.revision) return;
    const key = `${plugin.meta.id}:${plugin.revision}`;
    const existing = ensureInFlight.current.get(key);
    if (existing) return existing;
    const sig = catalogSigRef.current;
    const task = readMetadata<Category[]>(plugin, "catalog.getCategories", {}, false, false)
      .then(categories => {
        if (catalogSigRef.current !== sig) return;
        setTrees(prev => ({ ...prev, [plugin.meta.id]: { revision: plugin.revision, categories } }));
        setScanErrors(prev => {
          if (!(plugin.meta.id in prev)) return prev;
          const next = { ...prev };
          delete next[plugin.meta.id];
          return next;
        });
      })
      .catch(error => {
        if (catalogSigRef.current !== sig) return;
        const code = (error as { code?: string } | null)?.code;
        if (code !== "CANCELLED") {
          setScanErrors(prev => ({ ...prev, [plugin.meta.id]: pluginError(error) }));
        }
      })
      .finally(() => {
        ensureInFlight.current.delete(key);
      });
    ensureInFlight.current.set(key, task);
    return task;
  }, [catalogPlugins]);

  const indexedPluginIds = useMemo(
    () => new Set(catalogPlugins.filter(p => trees[p.meta.id]?.revision === p.revision).map(p => p.meta.id)),
    [catalogPlugins, trees],
  );

  const { byType, allCategories, unclassifiedCategories } = useMemo(() => {
    const buckets = Object.fromEntries(
      VIDEO_CATEGORY_TYPES.map(({ id, label }) => [
        id,
        {
          type: id,
          label,
          categories: [] as ClassifiedCategory[],
          plugins: [] as InstalledPlugin[],
          subTags: [] as string[],
          livePlugins: [] as InstalledPlugin[],
          feedPlugins: [] as InstalledPlugin[],
          articlePlugins: [] as InstalledPlugin[],
        },
      ]),
    ) as Record<VideoCategoryType, TypeBucket>;

    const pluginSets = Object.fromEntries(
      VIDEO_CATEGORY_TYPES.map(({ id }) => [id, new Set<string>()]),
    ) as Record<VideoCategoryType, Set<string>>;

    const subTagCounts = Object.fromEntries(
      VIDEO_CATEGORY_TYPES.map(({ id }) => [id, new Map<string, number>()]),
    ) as Record<VideoCategoryType, Map<string, number>>;

    const all: ClassifiedCategory[] = [];
    const unclassified: ClassifiedCategory[] = [];

    const addBucketPlugin = (type: VideoCategoryType, plugin: InstalledPlugin) => {
      const seen = pluginSets[type];
      if (!seen.has(plugin.meta.id)) {
        seen.add(plugin.meta.id);
        buckets[type].plugins.push(plugin);
      }
    };

    for (const plugin of rankedPlugins) {
      if (overrides.excludedPlugins[plugin.meta.id] === true) continue;

      const tree = trees[plugin.meta.id];
      if (tree && tree.revision === plugin.revision) {
        const classified = classifyPluginCategories(plugin, tree.categories, overrides);
        for (const rawEntry of classified) {
          let entry = rawEntry;
          if (!entry.overrideApplied && entry.confidence === "low" && sampleRefinements) {
            const refined = sampleRefinements.get(overrideKey(plugin.meta.id, entry.categoryId));
            if (refined && refined !== "other") {
              entry = { ...entry, types: [refined], confidence: "medium" };
            }
          }
          if (entry.mature && !mature) continue;

          all.push(entry);
          if (entry.confidence === "low" && entry.types.includes("other")) {
            unclassified.push(entry);
          }

          for (const type of entry.types) {
            buckets[type].categories.push(entry);
            addBucketPlugin(type, plugin);
            const tagMap = subTagCounts[type];
            for (const tag of entry.subTags) {
              tagMap.set(tag, (tagMap.get(tag) ?? 0) + 1);
            }
          }
        }
      }

      if (plugin.methods.includes("live.resolve")) {
        buckets.live.livePlugins.push(plugin);
        addBucketPlugin("live", plugin);
      }
      if (plugin.methods.includes("feed.list")) {
        buckets.short.feedPlugins.push(plugin);
        addBucketPlugin("short", plugin);
      }
      if (plugin.methods.includes("articles.list")) {
        buckets.other.articlePlugins.push(plugin);
        addBucketPlugin("other", plugin);
      }
    }

    for (const { id } of VIDEO_CATEGORY_TYPES) {
      buckets[id].subTags = [...subTagCounts[id].entries()]
        .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0], "zh-CN"))
        .map(([tag]) => tag);
    }

    return { byType: buckets, allCategories: all, unclassifiedCategories: unclassified };
  }, [rankedPlugins, trees, overrides, sampleRefinements, mature]);

  return {
    byType,
    allCategories,
    unclassifiedCategories,
    hydrated: hydratedSig === catalogSig,
    indexedPluginIds,
    ensurePlugin,
    scanning,
    scanProgress,
    unindexedCount: unindexedPlugins.length,
    scanErrors,
    scanMissing,
    rescanAll,
    cancelScan,
  };
}
