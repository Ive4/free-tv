import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { isAndroidTv, isMobile } from "../environment";
import { registerBackHandler } from "../back";
import { Button, GlassNativeSelect, IconButton, Panel } from "../components/ui";
import { GlassCard } from "../components/liquid-glass/glass-card";
import { GlassInput } from "../components/liquid-glass/glass-input";
import { FREETV_DIALOG_OPTICS, FREETV_INPUT_OPTICS, useGlassPreferences } from "../components/liquidGlassSupport";
import { IChevR, IClose, IFileText, IFilter, IList, IRefresh, IRestore, ISearch, ISource, ISparkF, ITheater } from "../icons";
import { useHost } from "./HostContext";
import { useStore } from "../store";
import { pluginError, type InstalledPlugin } from "./client";
import type { Category, MediaItem } from "./protocol";
import { copyText } from "./RepairBackfillForm";
import SearchPosters from "./SearchPosters";
import { type SearchHit } from "./searchModel";
import SourceDiagnosisDialog, { type SourceDiagnosisContext } from "./SourceDiagnosisDialog";
import { SourceTypeLabel, sourceType } from "./sourceGroups";
import { PageLoadMore } from "./usePagedPlugin";
import {
  CategoryListing,
  CategoryLoading,
  EmptySources,
  Notice,
  pendingCategoryUndo,
  setManualInvalidAvailability,
  takePendingCategoryUndo,
  type OpenMedia,
  type RecentManualInvalid,
} from "./BrowsePages";
import {
  buildCategoryAiPrompt,
  emptyCategoryOverrides,
  inferTypeFromSamples,
  overrideKey,
  parseCategoryAiBackfill,
  readCategoryOverrides,
  VIDEO_CATEGORY_TYPES,
  writeCategoryOverrides,
  type CategoryOverrideMap,
  type ClassifiedCategory,
  type VideoCategoryType,
} from "./categoryTaxonomy";
import { useCategoryDirectoryIndex, type TypeBucket } from "./useCategoryDirectoryIndex";
import { useTypeFeed, type TypeFeedTarget } from "./useTypeFeed";
import { resolveTypeCategoryTarget } from "./detailCategory";

const compact = isMobile && !isAndroidTv;

function selectTargetsForType(
  bucket: TypeBucket,
  selectedPluginId: string,
  selectedSubTag: string,
): TypeFeedTarget[] {
  const pluginById = new Map(bucket.plugins.map(p => [p.meta.id, p]));
  const filtered = bucket.categories.filter(cat => {
    if (selectedPluginId && cat.pluginId !== selectedPluginId) return false;
    if (selectedSubTag && !cat.subTags.includes(selectedSubTag)) return false;
    return true;
  });

  const byPlugin = new Map<string, ClassifiedCategory[]>();
  for (const cat of filtered) {
    const list = byPlugin.get(cat.pluginId);
    if (list) list.push(cat);
    else byPlugin.set(cat.pluginId, [cat]);
  }

  const confidenceWeight = (c: ClassifiedCategory["confidence"]) => (c === "high" ? 0 : c === "medium" ? 1 : 2);
  const targets: TypeFeedTarget[] = [];

  for (const plugin of bucket.plugins) {
    const cats = byPlugin.get(plugin.meta.id);
    if (!cats?.length) continue;
    let picked: ClassifiedCategory[];
    if (!selectedPluginId && !selectedSubTag) {
      const general = cats.find(c => c.isGeneral);
      picked = general
        ? [general]
        : [...cats].sort((a, b) => confidenceWeight(a.confidence) - confidenceWeight(b.confidence)).slice(0, 2);
    } else {
      picked = [...cats].sort((a, b) => confidenceWeight(a.confidence) - confidenceWeight(b.confidence)).slice(0, 4);
    }
    for (const category of picked) {
      const targetPlugin = pluginById.get(category.pluginId);
      if (targetPlugin) targets.push({ plugin: targetPlugin, category });
    }
  }

  return targets;
}

export default function TypeCategoryView({ open, manage, openContent }: {
  open: OpenMedia;
  manage: (focusId?: string) => void;
  openContent?: (kind: "live" | "articles" | "feed", pluginId: string) => void;
}) {
  const { theme } = useGlassPreferences();
  const {
    categoryLaunch,
    clearCategoryLaunch,
    typeCategorySelection,
    setTypeCategorySelection,
  } = useStore();
  const { activeType, selectedSubTag, selectedPluginId } = typeCategorySelection;
  const setActiveType = useCallback((activeType: VideoCategoryType) => {
    setTypeCategorySelection(prev => ({ ...prev, activeType }));
  }, [setTypeCategorySelection]);
  const setSelectedSubTag = useCallback((selectedSubTag: string) => {
    setTypeCategorySelection(prev => ({ ...prev, selectedSubTag }));
  }, [setTypeCategorySelection]);
  const setSelectedPluginId = useCallback((selectedPluginId: string) => {
    setTypeCategorySelection(prev => ({ ...prev, selectedPluginId }));
  }, [setTypeCategorySelection]);
  const { plugins, discoverySources, pluginList, prefs, reload } = useHost();
  const handledLaunchNonce = useRef<string | null>(null);
  const [ensuringPlugin, setEnsuringPlugin] = useState<string | null>(null);

  const available = useMemo(
    () => discoverySources.filter(p => ["catalog.getCategories", "live.resolve", "articles.list", "feed.list"]
      .some(method => p.methods.includes(method))),
    [discoverySources],
  );
  const allPluginMap = useMemo(
    () => Object.fromEntries(plugins.map(p => [p.meta.id, p])),
    [plugins],
  );
  const availableMap = useMemo(
    () => new Map(available.map(p => [p.meta.id, p])),
    [available],
  );

  const [overrides, setOverrides] = useState<CategoryOverrideMap>(readCategoryOverrides);
  const [sampleRefinements, setSampleRefinements] = useState<Map<string, VideoCategoryType>>(() => new Map());
  const pendingRefinements = useRef<Map<string, VideoCategoryType>>(new Map());

  const [searchText, setSearchText] = useState("");
  const [inspectMatch, setInspectMatch] = useState<{ plugin: InstalledPlugin; category: ClassifiedCategory } | null>(null);
  const [choice, setChoice] = useState<readonly SearchHit[] | null>(null);

  const [recentInvalid, setRecentInvalid] = useState<RecentManualInvalid | null>(() => pendingCategoryUndo);
  const [marking, setMarking] = useState(false);
  const [markError, setMarkError] = useState("");
  const [diagnosis, setDiagnosis] = useState<{ plugin: InstalledPlugin; context: SourceDiagnosisContext } | null>(null);

  const [openDialog, setOpenDialog] = useState<"sources" | "organize" | null>(null);
  const dialogRef = useRef<HTMLDialogElement>(null);
  const dialogTitleId = useId();
  const resultsScroll = useRef<HTMLDivElement>(null);

  const [organizeTab, setOrganizeTab] = useState<"unclassified" | "all">("unclassified");
  const [aiInput, setAiInput] = useState("");
  const [aiStatus, setAiStatus] = useState("");
  const [aiError, setAiError] = useState("");

  useEffect(() => {
    const pending = takePendingCategoryUndo();
    if (pending) setRecentInvalid(pending);
  }, []);

  const updateOverrides = useCallback((updater: (prev: CategoryOverrideMap) => CategoryOverrideMap) => {
    setOverrides(prev => {
      const next = updater(prev);
      writeCategoryOverrides(next);
      return next;
    });
  }, []);

  const index = useCategoryDirectoryIndex({
    plugins: available,
    mature: prefs.mature,
    concurrency: prefs.sourceCheckConcurrency,
    order: prefs.order,
    overrides,
    sampleRefinements,
  });

  // Flush passive sample inferences once the user leaves "other" so items don't vanish mid-scroll.
  useEffect(() => {
    if (activeType === "other" || pendingRefinements.current.size === 0) return;
    const queued = new Map(pendingRefinements.current);
    pendingRefinements.current.clear();
    setSampleRefinements(prev => {
      const next = new Map(prev);
      for (const [k, v] of queued) next.set(k, v);
      return next;
    });
  }, [activeType]);

  const handleSamples = useCallback((categoryKey: string, items: MediaItem[]) => {
    const inferred = inferTypeFromSamples(items);
    if (!inferred || inferred === "other") return;
    if (activeType === "other") {
      pendingRefinements.current.set(categoryKey, inferred);
      return;
    }
    setSampleRefinements(prev => {
      if (prev.get(categoryKey) === inferred) return prev;
      const next = new Map(prev);
      next.set(categoryKey, inferred);
      return next;
    });
  }, [activeType]);

  const activeBucket = index.byType[activeType];

  useEffect(() => {
    if (pluginList.kind !== "ready" || !index.hydrated || index.scanning || (categoryLaunch && handledLaunchNonce.current !== categoryLaunch.nonce)) return;
    if (selectedSubTag && !activeBucket.subTags.includes(selectedSubTag)) {
      setSelectedSubTag("");
    }
  }, [pluginList.kind, index.hydrated, index.scanning, activeBucket.subTags, selectedSubTag, categoryLaunch, setSelectedSubTag]);

  useEffect(() => {
    if (!categoryLaunch || handledLaunchNonce.current === categoryLaunch.nonce) return;
    if (!index.hydrated) return;
    const targetPlugin = availableMap.get(categoryLaunch.pluginId);
    if (
      targetPlugin
      && targetPlugin.methods.includes("catalog.getCategories")
      && !index.indexedPluginIds.has(targetPlugin.meta.id)
      && !index.scanErrors[targetPlugin.meta.id]
      && ensuringPlugin !== targetPlugin.meta.id
    ) {
      setEnsuringPlugin(targetPlugin.meta.id);
      void index.ensurePlugin(targetPlugin.meta.id).finally(() => {
        setEnsuringPlugin(current => (current === targetPlugin.meta.id ? null : current));
      });
      return;
    }
    if (ensuringPlugin === categoryLaunch.pluginId) return;

    const resolution = resolveTypeCategoryTarget(index, availableMap, categoryLaunch);
    if (resolution.kind === "inspect") {
      setInspectMatch({ plugin: resolution.plugin, category: resolution.category });
      setSearchText("");
      setChoice(null);
    } else if (resolution.kind === "type") {
      setActiveType(resolution.type);
      setSelectedSubTag(resolution.subTag ?? "");
      setSelectedPluginId("");
      setSearchText("");
      setInspectMatch(null);
      setChoice(null);
    } else {
      setSearchText(resolution.query);
      setInspectMatch(null);
      setChoice(null);
    }
    handledLaunchNonce.current = categoryLaunch.nonce;
    clearCategoryLaunch();
  }, [
    categoryLaunch,
    index.hydrated,
    index.indexedPluginIds,
    index.scanErrors,
    index.allCategories,
    index.byType,
    index.ensurePlugin,
    availableMap,
    ensuringPlugin,
    clearCategoryLaunch,
  ]);

  useEffect(() => {
    if (pluginList.kind !== "ready" || !index.hydrated || index.scanning) return;
    if (selectedPluginId && !activeBucket.plugins.some(p => p.meta.id === selectedPluginId)) {
      setSelectedPluginId("");
    }
  }, [pluginList.kind, index.hydrated, index.scanning, activeBucket.plugins, selectedPluginId, setSelectedPluginId]);

  const targets = useMemo(
    () => (searchText.trim() || inspectMatch ? [] : selectTargetsForType(activeBucket, selectedPluginId, selectedSubTag)),
    [activeBucket, selectedPluginId, selectedSubTag, searchText, inspectMatch],
  );

  const feedScopeKey = useMemo(
    () => JSON.stringify([
      activeType,
      selectedPluginId,
      selectedSubTag,
      targets.map(t => [t.plugin.meta.id, t.plugin.revision, t.category.categoryId]),
    ]),
    [activeType, selectedPluginId, selectedSubTag, targets],
  );

  const feed = useTypeFeed({
    targets,
    scopeKey: feedScopeKey,
    onSamples: handleSamples,
  });

  useLayoutEffect(() => {
    if (resultsScroll.current) resultsScroll.current.scrollTop = 0;
  }, [activeType, selectedSubTag, selectedPluginId, inspectMatch]);

  useLayoutEffect(() => {
    if (!openDialog) return;
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (!dialog.open) dialog.showModal();
    const unregister = registerBackHandler(() => {
      setOpenDialog(null);
      return true;
    });
    return () => {
      unregister();
      if (dialog.open) dialog.close();
    };
  }, [openDialog]);

  const undoEntry = recentInvalid && plugins.some(
    p => p.meta.id === recentInvalid.id && p.revision === recentInvalid.revision && p.enabled && p.sourceInvalid,
  ) ? recentInvalid : null;

  const markInvalid = useCallback(async (plugin: InstalledPlugin) => {
    if (marking || plugin.sourceInvalid) return;
    setMarking(true);
    setMarkError("");
    try {
      await setManualInvalidAvailability("manualInvalid", { id: plugin.meta.id, revision: plugin.revision });
      setRecentInvalid({ id: plugin.meta.id, name: plugin.meta.name, revision: plugin.revision });
      setInspectMatch(current => (current?.plugin.meta.id === plugin.meta.id ? null : current));
      await reload();
    } catch (failure) {
      setMarkError(pluginError(failure));
    } finally {
      setMarking(false);
    }
  }, [marking, reload]);

  const undoInvalid = useCallback(async (target: RecentManualInvalid) => {
    if (marking) return;
    setMarking(true);
    setMarkError("");
    try {
      await setManualInvalidAvailability("manualUndo", { id: target.id, revision: target.revision });
      setRecentInvalid(null);
      await reload();
    } catch (failure) {
      setMarkError(pluginError(failure));
    } finally {
      setMarking(false);
    }
  }, [marking, reload]);

  const normalizedQuery = searchText.trim().normalize("NFKC").toLowerCase();
  const categorySearchMatches = useMemo(() => {
    if (!normalizedQuery) return [];
    return index.allCategories.filter(cat => {
      const pluginName = allPluginMap[cat.pluginId]?.meta.name ?? "";
      const haystack = `${cat.label} ${cat.parentLabel ?? ""} ${cat.subTags.join(" ")} ${pluginName}`.normalize("NFKC").toLowerCase();
      return haystack.includes(normalizedQuery);
    });
  }, [index.allCategories, normalizedQuery, allPluginMap]);

  const capabilityEntries = useMemo(() => {
    if (!openContent) return [];
    if (activeType === "live") {
      return activeBucket.livePlugins.map(plugin => ({
        kind: "live" as const,
        label: "直播",
        Icon: ITheater,
        plugin,
      }));
    }
    if (activeType === "short") {
      return activeBucket.feedPlugins.map(plugin => ({
        kind: "feed" as const,
        label: "信息流",
        Icon: IList,
        plugin,
      }));
    }
    if (activeType === "other") {
      return activeBucket.articlePlugins.map(plugin => ({
        kind: "articles" as const,
        label: "图文",
        Icon: IFileText,
        plugin,
      }));
    }
    return [];
  }, [activeType, activeBucket, openContent]);

  const safeGroups = useMemo(
    () => feed.groups
      .map(group => ({ ...group, hits: group.hits.filter(hit => Boolean(allPluginMap[hit.pluginId])) }))
      .filter(group => group.hits.length > 0),
    [feed.groups, allPluginMap],
  );

  const openGroup = useCallback((group: readonly SearchHit[]) => {
    if (group.length > 1) setChoice(group);
    else open(group[0].pluginId, group[0].item.id, group[0].item);
  }, [open]);

  const selectType = useCallback((type: VideoCategoryType) => {
    setActiveType(type);
    setSelectedSubTag("");
    setSelectedPluginId("");
    setSearchText("");
    setInspectMatch(null);
    setChoice(null);
  }, []);

  const openOrganizeDialog = useCallback(() => {
    setOrganizeTab(index.unclassifiedCategories.length > 0 ? "unclassified" : "all");
    setAiStatus("");
    setAiError("");
    setOpenDialog("organize");
  }, [index.unclassifiedCategories.length]);

  const organizeItems = organizeTab === "unclassified" ? index.unclassifiedCategories : index.allCategories;

  const validCategoryKeys = useMemo(() => {
    const keys = new Set<string>();
    for (const cat of index.allCategories) {
      keys.add(overrideKey(cat.pluginId, cat.categoryId));
    }
    for (const key of Object.keys(overrides.categories)) {
      keys.add(key);
    }
    return keys;
  }, [index.allCategories, overrides.categories]);

  const handleCopyAiPrompt = async () => {
    const sourceList = (organizeTab === "unclassified" && index.unclassifiedCategories.length > 0)
      ? index.unclassifiedCategories
      : index.allCategories;
    const promptItems = sourceList.slice(0, 200).map(cat => ({
      pluginId: cat.pluginId,
      pluginName: allPluginMap[cat.pluginId]?.meta.name ?? cat.pluginId,
      categoryId: cat.categoryId,
      label: cat.label,
      parentLabel: cat.parentLabel,
    }));
    setAiError("");
    try {
      await copyText(buildCategoryAiPrompt(promptItems));
      setAiStatus(`已复制 ${promptItems.length} 条栏目提示词`);
    } catch (failure) {
      setAiError(failure instanceof Error ? failure.message : "复制提示词失败");
    }
  };

  const handleApplyAiBackfill = () => {
    setAiError("");
    setAiStatus("");
    try {
      const parsed = parseCategoryAiBackfill(aiInput, validCategoryKeys);
      updateOverrides(prev => ({
        ...prev,
        categories: { ...prev.categories, ...parsed.entries },
      }));
      setAiInput("");
      setAiStatus(
        parsed.ignoredCount > 0
          ? `已应用 ${parsed.appliedCount} 条归类，忽略 ${parsed.ignoredCount} 条未知项`
          : `已应用 ${parsed.appliedCount} 条归类`,
      );
    } catch (failure) {
      setAiError(failure instanceof Error ? failure.message : "应用归类失败");
    }
  };

  const excludedPluginList = useMemo(
    () => Object.keys(overrides.excludedPlugins)
      .filter(id => overrides.excludedPlugins[id])
      .map(id => availableMap.get(id) ?? allPluginMap[id])
      .filter((p): p is InstalledPlugin => Boolean(p)),
    [overrides.excludedPlugins, availableMap, allPluginMap],
  );

  const inspectCategoryModel: Category | null = inspectMatch
    ? { id: inspectMatch.category.categoryId, label: inspectMatch.category.label }
    : null;

  const hasPreamble = Boolean(
    markError
    || undoEntry
    || index.scanning
    || index.unindexedCount > 0
    || capabilityEntries.length > 0,
  );

  return <div className={"hpp-page hpp-category-page refined-page discovery-page type-category-page" + (compact ? " refined-mobile" : "")}>
    <div className="category-page-body">
      {!available.length ? <>
        {(markError || undoEntry) && <div className="category-page-preamble">
          <Notice error={markError}/>
          {undoEntry && <div className="category-invalid-banner" role="status">
            <span>已将「{undoEntry.name}」设为无效</span>
            <div className="category-invalid-banner-actions">
              <Button size="sm" disabled={marking} onClick={() => void undoInvalid(undoEntry)}>撤销</Button>
              <IconButton size="sm" aria-label="关闭无效提示" onClick={() => setRecentInvalid(null)}><IClose size={16}/></IconButton>
            </div>
          </div>}
        </div>}
        <div className="hpp-scroll"><div className="hpp-content"><EmptySources manage={() => manage()}/></div></div>
      </> : <div className="refined-category-layout">
        <aside className="refined-category-sidebar">
          <div className="type-category-search-box">
            <GlassInput
              size={compact ? "md" : "sm"}
              data-theme={theme}
              className="type-category-search-input w-full"
              type="search"
              aria-label="查找栏目"
              placeholder="找栏目，如 短剧、4K、韩剧…"
              clearLabel="清除栏目查找"
              value={searchText}
              onValueChange={value => {
                setSearchText(value);
                if (!value.trim()) setInspectMatch(null);
              }}
              onClear={() => {
                setSearchText("");
                setInspectMatch(null);
              }}
              onKeyDown={event => {
                if (event.key === "Escape" && (searchText || inspectMatch)) {
                  event.preventDefault();
                  event.stopPropagation();
                  setSearchText("");
                  setInspectMatch(null);
                }
              }}
              blur={6}
              tint={theme === "dark" ? 0.62 : 0.82}
              optics={FREETV_INPUT_OPTICS}
            />
          </div>
          <div className="refined-category-directory category-directory">
            <nav aria-label="视频类型">
              {VIDEO_CATEGORY_TYPES.map(({ id, label }) => {
                const count = index.byType[id].plugins.length;
                const pressed = !normalizedQuery && !inspectMatch && activeType === id;
                return <button type="button" key={id} aria-pressed={pressed} onClick={() => selectType(id)}>
                  <span>{label}</span>
                  {count > 0 && <small>{count}</small>}
                </button>;
              })}
            </nav>
          </div>
        </aside>

        <div className="refined-category-results">
          {hasPreamble && <div className="category-page-preamble">
            <Notice error={markError}/>
            {undoEntry && <div className="category-invalid-banner" role="status">
              <span>已将「{undoEntry.name}」设为无效</span>
              <div className="category-invalid-banner-actions">
                <Button size="sm" disabled={marking} onClick={() => void undoInvalid(undoEntry)}>撤销</Button>
                <IconButton size="sm" aria-label="关闭无效提示" onClick={() => setRecentInvalid(null)}><IClose size={16}/></IconButton>
              </div>
            </div>}
            {(index.scanning || index.unindexedCount > 0) && <div className="type-category-scan-banner" role="status">
              <span>
                {index.scanning
                  ? `正在扫描片源目录 ${index.scanProgress.done}/${index.scanProgress.total}…`
                  : `还有 ${index.unindexedCount} 个片源未读取目录`}
              </span>
              <div className="type-category-scan-actions">
                {index.scanning
                  ? <Button size="sm" onClick={index.cancelScan}>停止</Button>
                  : <Button size="sm" onClick={index.scanMissing}>扫描目录</Button>}
              </div>
            </div>}
            {!normalizedQuery && !inspectMatch && capabilityEntries.length > 0 && <nav className="hpp-content-entries" aria-label="其他内容">
              {capabilityEntries.map(({ kind, label, Icon, plugin }) =>
                <Button size="sm" key={`${kind}:${plugin.meta.id}`} aria-label={`${label} · ${plugin.meta.name}`}
                  onClick={() => openContent?.(kind, plugin.meta.id)}>
                  <span className="category-entry-icon"><Icon size={18}/></span>
                  <strong>{plugin.meta.name}</strong>
                  <small>{label}</small>
                  <IChevR size={16}/>
                </Button>)}
            </nav>}
          </div>}

          {inspectMatch && inspectCategoryModel ? (
            <div ref={resultsScroll} className="category-results-scroll hpp-scroll">
              <div className="category-search-heading">
                <h2>{inspectMatch.plugin.meta.name} · {inspectMatch.category.label}</h2>
                <Button size="sm" onClick={() => setInspectMatch(null)}>返回</Button>
              </div>
              <CategoryListing
                key={`${inspectMatch.plugin.meta.id}:${inspectMatch.plugin.revision}:${inspectCategoryModel.id}`}
                category={inspectCategoryModel}
                plugin={inspectMatch.plugin}
                open={open}
                marking={marking}
                onDiagnose={context => setDiagnosis({ plugin: inspectMatch.plugin, context })}
                onMarkInvalid={() => void markInvalid(inspectMatch.plugin)}
              />
            </div>
          ) : normalizedQuery ? (
            <div ref={resultsScroll} className="category-results-scroll hpp-scroll">
              <div className="category-search-heading">
                <h2>栏目查找 · {searchText.trim()}</h2>
                <Button size="sm" onClick={() => setSearchText("")}>清除</Button>
              </div>
              {categorySearchMatches.length ? (
                <div className="type-category-matches" role="list" aria-label="匹配的栏目">
                  {categorySearchMatches.map(cat => {
                    const plugin = availableMap.get(cat.pluginId);
                    if (!plugin) return null;
                    return <button
                      type="button"
                      role="listitem"
                      key={overrideKey(cat.pluginId, cat.categoryId)}
                      className="type-category-match-item"
                      onClick={() => setInspectMatch({ plugin, category: cat })}
                    >
                      <strong>{cat.label}</strong>
                      <small>{plugin.meta.name}{cat.parentLabel ? ` · ${cat.parentLabel}` : ""}</small>
                    </button>;
                  })}
                </div>
              ) : (
                <p className="hpp-muted">未找到匹配的栏目{index.unindexedCount > 0 ? "，可先扫描其余片源目录" : ""}。</p>
              )}
            </div>
          ) : (
            <div ref={resultsScroll} className="category-results-scroll hpp-scroll">
              <div className="type-category-toolbar">
                {activeBucket.subTags.length > 0 && (
                  <div className="type-category-subtags" role="group" aria-label="子题材">
                    <Button size="sm" aria-pressed={!selectedSubTag} onClick={() => { setSelectedSubTag(""); setChoice(null); }}>
                      全部
                    </Button>
                    {activeBucket.subTags.map(tag => (
                      <Button size="sm" key={tag} aria-pressed={selectedSubTag === tag}
                        onClick={() => { setSelectedSubTag(tag); setChoice(null); }}>
                        {tag}
                      </Button>
                    ))}
                  </div>
                )}
                <div className="type-category-actions">
                  <Button size="sm" aria-haspopup="dialog" onClick={() => setOpenDialog("sources")}>
                    <ISource size={15}/>
                    <span>{selectedPluginId ? allPluginMap[selectedPluginId]?.meta.name || "来源" : `来源 (${activeBucket.plugins.length})`}</span>
                  </Button>
                  <Button size="sm" aria-haspopup="dialog" onClick={openOrganizeDialog}>
                    <IFilter size={15}/>
                    <span>整理{index.unclassifiedCategories.length > 0 ? ` (${index.unclassifiedCategories.length})` : ""}</span>
                  </Button>
                  {targets.length > 0 && (
                    <IconButton size="sm" aria-label="刷新当前类型" title="刷新" onClick={feed.refresh}>
                      <IRefresh size={16}/>
                    </IconButton>
                  )}
                </div>
              </div>

              {choice && (
                <Panel className="hpp-source-choice legacy-search-options">
                  <div className="flex items-center justify-between mb-3">
                    <h2 className="text-sm font-bold">选择内容来源</h2>
                    <Button size="sm" onClick={() => setChoice(null)} className="text-primary text-xs">关闭</Button>
                  </div>
                  {choice.map(hit => {
                    const plugin = allPluginMap[hit.pluginId];
                    return plugin && (
                      <Button className="search-source-choice" key={`${hit.pluginId}:${hit.item.id}`}
                        onClick={() => open(hit.pluginId, hit.item.id, hit.item)}>
                        <span>{plugin.meta.name} · {hit.item.title}</span>
                        <SourceTypeLabel type={sourceType(plugin)}/>
                      </Button>
                    );
                  })}
                </Panel>
              )}

              {feed.busy && !safeGroups.length ? (
                <CategoryLoading label={`正在加载${activeBucket.label}`}/>
              ) : safeGroups.length > 0 ? (
                <div className="type-category-grid">
                  <SearchPosters groups={safeGroups} plugins={allPluginMap} open={openGroup}/>
                </div>
              ) : targets.length === 0 ? (
                <p className="hpp-muted">
                  {capabilityEntries.length > 0
                    ? "点击上方入口即可浏览内容。"
                    : index.scanning || !index.hydrated
                      ? "正在读取片源分类目录…"
                      : index.unindexedCount > 0
                        ? "当前已读取目录的片源暂无该类型内容，可点击上方「扫描目录」补齐其余片源。"
                        : "当前类型暂无匹配栏目，可点右上角「整理」归类或切换其他类型。"}
                </p>
              ) : !feed.loadingMore && !feed.failedSources.length ? (
                <p className="hpp-muted">暂无内容</p>
              ) : null}

              {feed.failedSources.length > 0 && (
                <div className="type-category-failures">
                  {feed.failedSources.map(({ plugin, category, message }) => (
                    <div key={overrideKey(plugin.meta.id, category.categoryId)} className="category-source-feedback">
                      <Notice error={`${plugin.meta.name} · ${category.label}：${message}`}/>
                      <div className="category-state-actions">
                        <Button size="sm" onClick={() => feed.retrySource(plugin.meta.id, category.categoryId)}>重试</Button>
                        <Button size="sm" disabled={marking}
                          onClick={() => setDiagnosis({
                            plugin,
                            context: {
                              scene: `${activeBucket.label} · ${category.label}`,
                              error: message,
                              onRetry: () => feed.retrySource(plugin.meta.id, category.categoryId),
                            },
                          })}>
                          诊断
                        </Button>
                        <Button size="sm" className="danger" disabled={marking} onClick={() => void markInvalid(plugin)}>设为无效</Button>
                      </div>
                    </div>
                  ))}
                </div>
              )}

              {targets.length > 0 && (safeGroups.length > 0 || feed.hasMore) && (
                <PageLoadMore
                  next={feed.hasMore ? "more" : null}
                  busy={feed.loadingMore}
                  error=""
                  more={feed.loadMore}
                  label="加载更多"
                />
              )}
            </div>
          )}
        </div>
      </div>}
    </div>

    <dialog
      ref={dialogRef}
      className="category-source-overview type-category-dialog"
      aria-labelledby={openDialog ? dialogTitleId : undefined}
      onCancel={event => { event.preventDefault(); setOpenDialog(null); }}
      onClick={event => { if (event.target === event.currentTarget) setOpenDialog(null); }}
    >
      {openDialog === "sources" && (
        <GlassCard as="div" blur={12} tint={theme === "dark" ? 0.8 : 0.9} optics={FREETV_DIALOG_OPTICS} className="category-overview-frame">
          <header className="category-overview-header">
            <h2 id={dialogTitleId}>{activeBucket.label} · 来源筛选</h2>
            <span>{activeBucket.plugins.length} 个片源</span>
            <div className="category-overview-actions">
              <IconButton size="sm" aria-label="关闭来源筛选" className="source-strip-control" onClick={() => setOpenDialog(null)}>
                <IClose size={18}/>
              </IconButton>
            </div>
          </header>
          <div className="type-category-dialog-body">
            <div className="type-category-source-list">
              <Button size="sm" aria-pressed={!selectedPluginId} onClick={() => { setSelectedPluginId(""); setChoice(null); setOpenDialog(null); }}>
                全部来源（聚合）
              </Button>
              {activeBucket.plugins.map(plugin => (
                <div key={plugin.meta.id} className="type-category-source-row">
                  <Button size="sm" className="type-category-source-pick" aria-pressed={selectedPluginId === plugin.meta.id}
                    onClick={() => { setSelectedPluginId(plugin.meta.id); setChoice(null); setOpenDialog(null); }}>
                    <ISource size={15}/>
                    <span>{plugin.meta.name}</span>
                  </Button>
                  <Button size="sm" className="type-category-source-exclude"
                    aria-label={`移出聚合 ${plugin.meta.name}`}
                    onClick={() => {
                      updateOverrides(prev => ({
                        ...prev,
                        excludedPlugins: { ...prev.excludedPlugins, [plugin.meta.id]: true },
                      }));
                      if (selectedPluginId === plugin.meta.id) setSelectedPluginId("");
                    }}>
                    移出聚合
                  </Button>
                </div>
              ))}
            </div>
            {excludedPluginList.length > 0 && (
              <section className="type-category-excluded">
                <h3>已移出聚合的片源</h3>
                <div className="type-category-source-list">
                  {excludedPluginList.map(plugin => (
                    <div key={plugin.meta.id} className="type-category-source-row">
                      <span>{plugin.meta.name}</span>
                      <Button size="sm" onClick={() => {
                        updateOverrides(prev => {
                          const nextExcluded = { ...prev.excludedPlugins };
                          delete nextExcluded[plugin.meta.id];
                          return { ...prev, excludedPlugins: nextExcluded };
                        });
                      }}>
                        恢复聚合
                      </Button>
                    </div>
                  ))}
                </div>
              </section>
            )}
          </div>
        </GlassCard>
      )}

      {openDialog === "organize" && (
        <GlassCard as="div" blur={12} tint={theme === "dark" ? 0.8 : 0.9} optics={FREETV_DIALOG_OPTICS} className="category-overview-frame">
          <header className="category-overview-header">
            <h2 id={dialogTitleId}>分类整理</h2>
            <span>{index.allCategories.length} 个栏目</span>
            <div className="category-overview-actions">
              <IconButton size="sm" aria-label="关闭分类整理" className="source-strip-control" onClick={() => setOpenDialog(null)}>
                <IClose size={18}/>
              </IconButton>
            </div>
          </header>
          <div className="type-category-dialog-body">
            <div className="type-category-organize-tabs">
              <Button size="sm" aria-pressed={organizeTab === "unclassified"} onClick={() => setOrganizeTab("unclassified")}>
                待整理 ({index.unclassifiedCategories.length})
              </Button>
              <Button size="sm" aria-pressed={organizeTab === "all"} onClick={() => setOrganizeTab("all")}>
                全部栏目 ({index.allCategories.length})
              </Button>
              <Button size="sm" onClick={() => index.rescanAll()} disabled={index.scanning}>
                <IRefresh size={14}/>重新扫描目录
              </Button>
              <Button size="sm" onClick={() => {
                updateOverrides(() => emptyCategoryOverrides());
                setAiStatus("已重置自定义归类");
                setAiError("");
              }}>
                <IRestore size={14}/>重置归类
              </Button>
            </div>

            <section className="type-category-ai-box" aria-label="AI 批量归类">
              <div className="type-category-ai-head">
                <strong><ISparkF size={15}/>AI 批量归类</strong>
                <Button size="sm" onClick={() => void handleCopyAiPrompt()} disabled={!index.allCategories.length}>
                  复制 AI 整理提示词
                </Button>
              </div>
              <textarea
                className="type-category-ai-input"
                aria-label="AI 归类 JSON"
                placeholder='粘贴 AI 返回的 JSON，例如：{ "pluginId::catId": ["short"] }'
                rows={4}
                value={aiInput}
                onChange={e => setAiInput(e.target.value)}
              />
              <div className="type-category-ai-actions">
                <Button size="sm" variant="primary" disabled={!aiInput.trim()} onClick={handleApplyAiBackfill}>
                  应用归类
                </Button>
                {aiStatus && <span className="type-category-ai-status" role="status">{aiStatus}</span>}
              </div>
              <Notice error={aiError}/>
            </section>

            <div className="type-category-organize-list">
              {organizeItems.length === 0 ? (
                <p className="hpp-muted">
                  {organizeTab === "unclassified" ? "当前没有待整理的低置信度栏目。" : "暂无已索引的栏目。"}
                </p>
              ) : organizeItems.slice(0, 150).map(cat => {
                const key = overrideKey(cat.pluginId, cat.categoryId);
                const pluginName = allPluginMap[cat.pluginId]?.meta.name ?? cat.pluginId;
                return (
                  <div key={key} className="type-category-organize-row">
                    <div className="type-category-organize-meta">
                      <strong>{cat.label}</strong>
                      <small>{pluginName}{cat.parentLabel ? ` · ${cat.parentLabel}` : ""}</small>
                    </div>
                    <GlassNativeSelect
                      aria-label={`归类 ${pluginName} ${cat.label}`}
                      value={cat.types[0] ?? "other"}
                      onChange={event => {
                        const value = event.target.value;
                        updateOverrides(prev => {
                          const nextCategories = { ...prev.categories };
                          if (value === "__auto__") delete nextCategories[key];
                          else if (value === "exclude") nextCategories[key] = "exclude";
                          else nextCategories[key] = [value as VideoCategoryType];
                          return { ...prev, categories: nextCategories };
                        });
                      }}
                    >
                      {VIDEO_CATEGORY_TYPES.map(t => (
                        <option key={t.id} value={t.id}>{t.label}</option>
                      ))}
                      <option value="exclude">移出聚合</option>
                      {cat.overrideApplied && <option value="__auto__">恢复自动</option>}
                    </GlassNativeSelect>
                  </div>
                );
              })}
            </div>
          </div>
        </GlassCard>
      )}
    </dialog>

    {diagnosis && (
      <SourceDiagnosisDialog
        key={diagnosis.plugin.meta.id}
        plugin={diagnosis.plugin}
        context={diagnosis.context}
        marking={marking}
        onClose={() => setDiagnosis(null)}
        onManage={id => manage(id)}
        onMarkInvalid={() => void markInvalid(plugins.find(p => p.meta.id === diagnosis.plugin.meta.id) ?? diagnosis.plugin)}
      />
    )}
  </div>;
}
