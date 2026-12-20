import { isAndroidTv, isMobile } from "../environment";
import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
const compact = isMobile && !isAndroidTv;
import { Button, GlassNativeSelect, IconButton, Panel, SegmentedControl } from "../components/ui";
import { registerBackHandler } from "../back";
import { useStore } from "../store";
import { useHost } from "./HostContext";
import { pluginCommand, pluginError, type InstalledPlugin } from "./client";
import { peekMetadata } from "./metadataCache";
import { usePluginRequests } from "./usePluginRequests";
import type { Category, Filter, FilterOption, MediaItem } from "./protocol";
import MediaCards from "./MediaCards";
import { searchHitKey, type SearchHit } from "./searchModel";
import { PageLoadMore, usePagedPlugin } from "./usePagedPlugin";
import SearchPosters from "./SearchPosters";
import CategorySourcePicker from "./CategorySourcePicker";
import PluginListFeedback from "./PluginListFeedback";
import SourceStrip from "./SourceStrip";
import { SourceTypeLabel, sourceType } from "./sourceGroups";
import SourceDiagnosisDialog, { type SourceDiagnosisContext } from "./SourceDiagnosisDialog";
import { PluginProxyDialog } from "./PlayerProxyPanel";
import TypeCategoryView from "./TypeCategoryView";
import { useSearchResults, type SearchSourceResult } from "./useSearchResults";
import { ICpu, IGrid, IChevR, ISearch, IClose, ISettings, IFireF, IFileText, IList, ITheater, ICheck, IChevronDown, IHist, ISource, IFilter } from "../icons";
import { GlassCard } from "../components/liquid-glass/glass-card";
import { GlassInput } from "../components/liquid-glass/glass-input";
import { GlassLayer } from "../components/liquid-glass/glass-layer";
import { FREETV_DIALOG_OPTICS, FREETV_INPUT_OPTICS, useGlassPreferences } from "../components/liquidGlassSupport";
import { resolveSourceCategoryTarget } from "./detailCategory";
import "./discovery.css";

// Cache fulfilled metadata only. A view owns its in-flight request and may cancel it.

export type OpenMedia = (pluginId:string,mediaId:string,item?:MediaItem)=>void;
export function BrowseFrame({title,children,tools,className=""}:{title:string;children:React.ReactNode;tools?:React.ReactNode;className?:string}) {
  return <div className={`hpp-page ${className}`}><header className="hpp-header"><div><h1>{title}</h1></div><div className="hpp-header-tools">{tools}</div></header><div className="hpp-scroll"><div className="hpp-content">{children}</div></div></div>;
}
export function Notice({error}:{error:string}){return error?<p role="alert" className="hpp-error">{error}</p>:null;}
export function EmptySources({ manage }: { manage: () => void }) {
  const { pluginList, reload } = useHost();
  return <div className="hpp-empty">
    {pluginList.kind !== "ready" ? <PluginListFeedback state={pluginList} retry={reload}/> : <>
      <h2>从一个插件开始</h2><p>导入你选择的数据源，发现影视、短剧与更多内容。</p><Button variant="primary" onClick={manage}>管理插件</Button>
    </>}
  </div>;
}
function SearchScope({ sources, chosen }: { sources: InstalledPlugin[]; chosen: InstalledPlugin[] }) {
  const { prefs: { searchMode, searchIds }, setPrefs } = useHost();
  const group = useId();
  const selected = new Set(chosen.map(source => source.meta.id));
  return <div className="hpp-scope">
    <SegmentedControl className="refined-scope-segments" label="搜索模式" value={searchMode}
      options={[{ value: "all", label: "全部" }, { value: "single", label: "单选" }, { value: "multiple", label: "多选" }]}
      onChange={mode => setPrefs({ searchMode: mode, searchIds: searchIds.length ? searchIds : sources.slice(0, 1).map(source => source.meta.id) })}/>
    {searchMode !== "all" && sources.length > 0 && <fieldset className="search-scope-sources" aria-label="选择片源">
      {sources.map(({ meta: { id, name } }) => <label className={selected.has(id) ? "is-checked" : undefined} key={id}>
        <input type={searchMode === "single" ? "radio" : "checkbox"} name={group} checked={selected.has(id)}
          onChange={event => {
            const ids = searchMode === "single" ? [id]
              : event.currentTarget.checked ? [...searchIds, id] : searchIds.filter(sourceId => sourceId !== id);
            setPrefs({ searchIds: ids });
          }}/>
        <span>{name}</span>
      </label>)}
    </fieldset>}
  </div>;
}
export type RecentManualInvalid = { id: string; name: string; revision: string };
export let pendingCategoryUndo: RecentManualInvalid | null = null;

export function takePendingCategoryUndo(): RecentManualInvalid | null {
  const pending = pendingCategoryUndo;
  pendingCategoryUndo = null;
  return pending;
}

export async function setManualInvalidAvailability(mode: "manualInvalid" | "manualUndo", target: { id: string; revision: string }) {
  await pluginCommand("source.setAvailability", { mode, targets: [target] });
}

export function useManualInvalidAction(plugin: InstalledPlugin, onSuccess?: () => void) {
  const { reload } = useHost();
  const [marking, setMarking] = useState(false);
  const [markError, setMarkError] = useState("");
  const markInvalid = useCallback(async () => {
    if (marking || plugin.sourceInvalid) return;
    setMarking(true);
    setMarkError("");
    try {
      await setManualInvalidAvailability("manualInvalid", { id: plugin.meta.id, revision: plugin.revision });
      pendingCategoryUndo = { id: plugin.meta.id, name: plugin.meta.name, revision: plugin.revision };
      await reload();
      onSuccess?.();
    } catch (failure) {
      setMarkError(pluginError(failure));
    } finally {
      setMarking(false);
    }
  }, [marking, onSuccess, plugin.meta.id, plugin.meta.name, plugin.revision, plugin.sourceInvalid, reload]);
  return { marking, markError, markInvalid };
}

type OpenFilterPanel =
  | { kind: "filter"; id: string }
  | { kind: "menu" }
  | null;

function filterSummary(filter: Filter, selectedIds: string[]) {
  if (!selectedIds.length) return "不限";
  const labels = filter.options.filter(option => selectedIds.includes(option.id)).map(option => option.label);
  if (!labels.length) return "不限";
  return labels.length === 1 ? labels[0] : `${labels[0]} +${labels.length - 1}`;
}

export function FilterControls({
  filters,
  values,
  change,
  sorts,
  sort,
  onSortChange,
  tvMenuKey = false,
}: {
  filters: Filter[];
  values: Record<string, string[]>;
  change: (v: Record<string, string[]>) => void;
  sorts?: FilterOption[];
  sort?: string;
  onSortChange?: (sort: string) => void;
  tvMenuKey?: boolean;
}) {
  const app = useStore();
  const isTvSurface = Boolean(app?.isTv || app?.desktopTvMode);
  const { theme } = useGlassPreferences();
  const [openPanel, setOpenPanel] = useState<OpenFilterPanel>(null);
  const [floatingPos, setFloatingPos] = useState<{ left: number; top: number } | null>(null);
  const hostRef = useRef<HTMLDivElement>(null);
  const menuTriggerRef = useRef<HTMLButtonElement>(null);
  const chipRefs = useRef<Record<string, HTMLButtonElement | null>>({});
  const panelRef = useRef<HTMLDivElement>(null);
  const openerRef = useRef<HTMLElement | null>(null);
  const titleId = useId();

  const activeFilterCount = filters.reduce((count, filter) => count + ((values[filter.id]?.length ?? 0) > 0 ? 1 : 0), 0);
  const hasAnyResettable = activeFilterCount > 0 || Boolean(sort && onSortChange);

  const closePanel = useCallback((restoreFocus = true) => {
    setOpenPanel(null);
    setFloatingPos(null);
    if (restoreFocus) {
      const opener = openerRef.current;
      if (opener?.isConnected && !opener.closest("[inert]")) {
        queueMicrotask(() => opener.focus({ preventScroll: true }));
      }
    }
  }, []);

  useEffect(() => {
    setOpenPanel(null);
    setFloatingPos(null);
  }, [filters]);

  const openSingleFilter = (filterId: string) => {
    if (openPanel?.kind === "filter" && openPanel.id === filterId) {
      closePanel(true);
      return;
    }
    openerRef.current = chipRefs.current[filterId] ?? (document.activeElement instanceof HTMLElement ? document.activeElement : null);
    setFloatingPos(null);
    setOpenPanel({ kind: "filter", id: filterId });
  };

  const toggleMenu = useCallback((trigger?: HTMLElement | null) => {
    setOpenPanel(current => {
      if (current?.kind === "menu") {
        const opener = openerRef.current;
        if (opener?.isConnected && !opener.closest("[inert]")) {
          queueMicrotask(() => opener.focus({ preventScroll: true }));
        }
        return null;
      }
      openerRef.current = trigger ?? (document.activeElement instanceof HTMLElement ? document.activeElement : menuTriggerRef.current);
      setFloatingPos(null);
      return { kind: "menu" };
    });
  }, []);

  useEffect(() => {
    if (!tvMenuKey || !filters.length) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || event.altKey || event.ctrlKey || event.metaKey) return;
      if (event.key !== "ContextMenu" && event.key !== "Menu") return;
      const host = hostRef.current;
      if (!host || host.closest("[hidden], [inert], [aria-hidden=true]")) return;
      const inTv = Boolean(host.closest("[data-tv], [data-desktop-tv]"));
      if (!inTv) return;
      const activeModal = document.querySelector("dialog[open], [role=dialog][aria-modal=true], [data-tv-modal]");
      if (activeModal && (!panelRef.current || !activeModal.contains(panelRef.current))) return;
      event.preventDefault();
      toggleMenu();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [tvMenuKey, filters.length, toggleMenu]);

  useEffect(() => {
    if (!openPanel) return;
    return registerBackHandler(() => {
      closePanel(true);
      return true;
    }, 40);
  }, [openPanel, closePanel]);

  const activeFilter = openPanel?.kind === "filter" ? filters.find(filter => filter.id === openPanel.id) : undefined;
  const centeredMenu = openPanel?.kind === "menu" && (isTvSurface || compact);

  useLayoutEffect(() => {
    if (!openPanel) return;
    const panel = panelRef.current;
    if (!panel) return;
    const activeChoice = panel.querySelector<HTMLElement>("[data-tv-initial], [aria-pressed='true']") ??
      panel.querySelector<HTMLElement>("button:not(:disabled)");
    activeChoice?.focus({ preventScroll: true });

    if (centeredMenu) {
      setFloatingPos(null);
      return;
    }

    const anchor = openPanel.kind === "filter" ? chipRefs.current[openPanel.id] : menuTriggerRef.current;
    const updatePosition = () => {
      const currentPanel = panelRef.current;
      if (!currentPanel || !anchor) return;
      const rect = anchor.getBoundingClientRect();
      const box = currentPanel.getBoundingClientRect();
      const margin = 12;
      const maxLeft = Math.max(margin, window.innerWidth - box.width - margin);
      const left = Math.min(Math.max(margin, rect.left), maxLeft);
      const spaceBelow = window.innerHeight - rect.bottom - margin;
      const spaceAbove = rect.top - margin;
      const top = spaceBelow >= box.height + 8 || spaceBelow >= spaceAbove
        ? Math.min(rect.bottom + 8, Math.max(margin, window.innerHeight - box.height - margin))
        : Math.max(margin, rect.top - box.height - 8);
      setFloatingPos({ left, top });
    };

    updatePosition();
    window.addEventListener("resize", updatePosition);
    return () => window.removeEventListener("resize", updatePosition);
  }, [openPanel, centeredMenu]);

  if (!filters.length) return null;

  const selectOption = (filter: Filter, optionId: string | null) => {
    if (optionId === null) {
      change({ ...values, [filter.id]: [] });
      if (openPanel?.kind === "filter") closePanel(true);
      return;
    }
    if (filter.multiple) {
      const current = values[filter.id] || [];
      const next = current.includes(optionId) ? current.filter(id => id !== optionId) : [...current, optionId];
      change({ ...values, [filter.id]: next });
      return;
    }
    change({ ...values, [filter.id]: [optionId] });
    if (openPanel?.kind === "filter") closePanel(true);
  };

  const renderFilterOptions = (filter: Filter) => {
    const selectedIds = values[filter.id] || [];
    const noneSelected = !selectedIds.length;
    return (
      <div className="browse-filter-options" role="group" aria-label={filter.label}>
        <button
          type="button"
          className="browse-filter-option"
          aria-pressed={noneSelected}
          data-tv-initial={noneSelected ? "" : undefined}
          onClick={() => selectOption(filter, null)}
        >
          不限
        </button>
        {filter.options.map(option => {
          const checked = selectedIds.includes(option.id);
          return (
            <button
              type="button"
              key={option.id}
              className="browse-filter-option"
              aria-pressed={checked}
              data-tv-initial={checked ? "" : undefined}
              onClick={() => selectOption(filter, option.id)}
            >
              {option.label}
            </button>
          );
        })}
      </div>
    );
  };

  const portalRoot = hostRef.current?.closest(".win-root") ?? (typeof document !== "undefined" ? document.body : null);
  const showMenuButton = tvMenuKey || filters.length > 1;

  return (
    <div ref={hostRef} className="hpp-filters browse-filters">
      {showMenuButton && (
        <button
          type="button"
          ref={menuTriggerRef}
          className={`browse-filter-menu-btn${activeFilterCount > 0 ? " is-active" : ""}${openPanel?.kind === "menu" ? " is-open" : ""}`}
          aria-haspopup="dialog"
          aria-expanded={openPanel?.kind === "menu"}
          aria-label={activeFilterCount > 0 ? `筛选菜单（已选 ${activeFilterCount} 项）` : "筛选菜单"}
          title={isTvSurface ? "筛选菜单（按遥控器菜单键也可展开）" : "展开全部筛选"}
          onClick={() => toggleMenu(menuTriggerRef.current)}
        >
          <IFilter size={15}/>
          <span className="browse-filter-menu-label">{isTvSurface ? "筛选菜单" : "筛选"}</span>
          {activeFilterCount > 0 && <span className="browse-filter-menu-count" aria-hidden="true">{activeFilterCount}</span>}
        </button>
      )}
      {filters.map(filter => {
        const selectedIds = values[filter.id] || [];
        const summary = filterSummary(filter, selectedIds);
        const isOpen = openPanel?.kind === "filter" && openPanel.id === filter.id;
        const isActive = selectedIds.length > 0;
        return (
          <button
            type="button"
            key={filter.id}
            ref={el => { chipRefs.current[filter.id] = el; }}
            className={`browse-filter-chip${isActive ? " is-active" : ""}${isOpen ? " is-open" : ""}`}
            aria-haspopup="dialog"
            aria-expanded={isOpen}
            aria-label={`${filter.label}：${summary}`}
            onClick={() => openSingleFilter(filter.id)}
          >
            <span className="browse-filter-chip-text">
              <span className="browse-filter-chip-label">{filter.label}</span>
              <span className="browse-filter-chip-sep" aria-hidden="true">：</span>
              <span className="browse-filter-chip-value">{summary}</span>
            </span>
            <IChevronDown size={14} className="browse-filter-chip-chevron"/>
          </button>
        );
      })}
      {activeFilterCount > 0 && (
        <button
          type="button"
          className="browse-filter-reset"
          aria-label="重置筛选"
          onClick={() => {
            change({});
            closePanel(false);
          }}
        >
          重置
        </button>
      )}
      {openPanel && portalRoot && createPortal(
        <div
          className={`browse-filter-backdrop${centeredMenu ? " is-centered" : ""}`}
          onMouseDown={event => {
            if (event.target === event.currentTarget) closePanel(false);
          }}
          onClick={event => {
            if (event.target === event.currentTarget) closePanel(false);
          }}
        >
          <GlassCard
            as="div"
            blur={12}
            tint={theme === "dark" ? 0.84 : 0.92}
            optics={FREETV_DIALOG_OPTICS}
            className={`hg-glass-modal browse-filter-popover${openPanel.kind === "menu" ? " is-menu" : ""}${centeredMenu ? " is-centered" : ""}`}
            style={!centeredMenu && floatingPos ? { left: floatingPos.left, top: floatingPos.top } : !centeredMenu ? { left: 0, top: 0, opacity: 0 } : undefined}
            role="dialog"
            aria-modal="true"
            aria-labelledby={titleId}
            data-tv-modal=""
            onKeyDown={event => {
              if (event.key === "Escape") {
                event.preventDefault();
                event.stopPropagation();
                closePanel(true);
              }
            }}
          >
            <div ref={panelRef} className="browse-filter-popover-inner">
              <header className="browse-filter-popover-head">
                <div className="browse-filter-popover-title">
                  <h3 id={titleId}>{activeFilter ? activeFilter.label : "筛选"}</h3>
                  {activeFilter?.multiple && <span className="browse-filter-popover-hint">可多选</span>}
                </div>
                <div className="browse-filter-popover-actions">
                  {openPanel.kind === "menu" && hasAnyResettable && (
                    <button
                      type="button"
                      className="browse-filter-clear-all"
                      onClick={() => {
                        change({});
                        onSortChange?.("");
                      }}
                    >
                      重置
                    </button>
                  )}
                  <IconButton
                    size="sm"
                    className="browse-filter-popover-close"
                    aria-label={activeFilter ? `关闭${activeFilter.label}` : "关闭筛选菜单"}
                    onClick={() => closePanel(true)}
                  >
                    <IClose size={16}/>
                  </IconButton>
                </div>
              </header>
              {activeFilter ? (
                <div className="browse-filter-popover-body">
                  {renderFilterOptions(activeFilter)}
                </div>
              ) : (
                <div className="browse-filter-menu-body">
                  {filters.map(filter => (
                    <section key={filter.id} className="browse-filter-menu-group" aria-label={filter.label}>
                      <div className="browse-filter-menu-group-head">
                        <h4>{filter.label}</h4>
                        {filter.multiple && <span>可多选</span>}
                      </div>
                      {renderFilterOptions(filter)}
                    </section>
                  ))}
                  {!!sorts?.length && onSortChange && (
                    <section className="browse-filter-menu-group" aria-label="排序">
                      <div className="browse-filter-menu-group-head">
                        <h4>排序</h4>
                      </div>
                      <div className="browse-filter-options" role="group" aria-label="排序">
                        <button
                          type="button"
                          className="browse-filter-option"
                          aria-pressed={!sort}
                          onClick={() => onSortChange("")}
                        >
                          默认
                        </button>
                        {sorts.map(option => (
                          <button
                            type="button"
                            key={option.id}
                            className="browse-filter-option"
                            aria-pressed={sort === option.id}
                            onClick={() => onSortChange(option.id)}
                          >
                            {option.label}
                          </button>
                        ))}
                      </div>
                    </section>
                  )}
                </div>
              )}
            </div>
          </GlassCard>
        </div>,
        portalRoot,
      )}
    </div>
  );
}
export function PluginCategory(props: {
  open: OpenMedia;
  manage: (focusId?: string) => void;
  openContent?: (kind: "live" | "articles" | "feed", pluginId: string) => void;
}) {
  const { prefs } = useHost();
  return prefs.categoryMode === "type"
    ? <TypeCategoryView {...props}/>
    : <SourceCategoryView {...props}/>;
}

function SourceCategoryView({ open, manage, openContent }: {
  open: OpenMedia;
  manage: (focusId?: string) => void;
  openContent?: (kind: "live" | "articles" | "feed", pluginId: string) => void;
}) {
  const { theme } = useGlassPreferences();
  const {
    categoryLaunch,
    clearCategoryLaunch,
    categoryPluginId: selected,
    setCategoryPluginId: setSelected,
    getCategoryChoice,
    setCategoryChoice,
  } = useStore();
  const { plugins, discoverySources, pluginList, reload } = useHost();
  const [launchFilters, setLaunchFilters] = useState<{ categoryId: string; values: Record<string, string[]>; nonce: string } | null>(null);
  const handledLaunchNonce = useRef<string | null>(null);
  const [recentInvalid, setRecentInvalid] = useState<RecentManualInvalid | null>(() => pendingCategoryUndo);
  const [marking, setMarking] = useState(false);
  const [markError, setMarkError] = useState("");
  const [diagnosis, setDiagnosis] = useState<{ plugin: InstalledPlugin; context: SourceDiagnosisContext } | null>(null);
  const [proxyOpen, setProxyOpen] = useState(false);
  const available = discoverySources.filter(p => ["catalog.getCategories", "live.resolve", "articles.list", "feed.list"]
    .some(method => p.methods.includes(method)));
  const current = available.find(p => p.meta.id === selected) || available[0];
  const currentId = current?.meta.id || "";
  const sourceKey = current ? `${current.meta.id}:${current.revision}` : "";
  const [pluginSearch, setPluginSearch] = useState({ sourceKey: "", text: "", query: "" });
  const searchState = pluginSearch.sourceKey === sourceKey
    ? pluginSearch
    : { sourceKey, text: "", query: "" };
  if (pluginSearch.sourceKey !== sourceKey) setPluginSearch(searchState);
  const searchText = searchState.text;
  const searchQuery = searchState.query;
  useEffect(() => {
    if (pluginList.kind === "ready" && selected !== currentId) {
      setSelected(currentId);
    }
  }, [pluginList.kind, selected, currentId, setSelected]);
  useEffect(() => { setMarkError(""); setDiagnosis(null); setProxyOpen(false); }, [currentId]);
  useEffect(() => {
    if (!pendingCategoryUndo) return;
    const pending = pendingCategoryUndo;
    pendingCategoryUndo = null;
    setRecentInvalid(pending);
  }, []);

  const undoEntry = recentInvalid && plugins.some(p => p.meta.id === recentInvalid.id && p.revision === recentInvalid.revision && p.enabled && p.sourceInvalid)
    ? recentInvalid : null;

  const markInvalid = useCallback(async (plugin: InstalledPlugin) => {
    if (marking || plugin.sourceInvalid) return;
    const index = available.findIndex(item => item.meta.id === plugin.meta.id);
    const fallback = available[index + 1] ?? available[index - 1];
    setMarking(true);
    setMarkError("");
    try {
      await setManualInvalidAvailability("manualInvalid", { id: plugin.meta.id, revision: plugin.revision });
      setRecentInvalid({ id: plugin.meta.id, name: plugin.meta.name, revision: plugin.revision });
      setSelected(fallback?.meta.id ?? "");
      await reload();
    } catch (failure) {
      setMarkError(pluginError(failure));
    } finally {
      setMarking(false);
    }
  }, [available, marking, reload]);

  const undoInvalid = useCallback(async (target: RecentManualInvalid) => {
    if (marking) return;
    setMarking(true);
    setMarkError("");
    try {
      await setManualInvalidAvailability("manualUndo", { id: target.id, revision: target.revision });
      setRecentInvalid(null);
      await reload();
      setSelected(target.id);
    } catch (failure) {
      setMarkError(pluginError(failure));
    } finally {
      setMarking(false);
    }
  }, [marking, reload]);

  const contentEntries = current && openContent
    ? ([["live", "live.resolve", "直播", ITheater], ["articles", "articles.list", "图文", IFileText], ["feed", "feed.list", "信息流", IList]] as const)
      .filter(([, method]) => current.methods.includes(method))
    : [];
  const hasCatalog = Boolean(current?.methods.includes("catalog.getCategories"));
  const hasSearch = Boolean(current?.methods.includes("search.search"));
  const activeSearchQuery = hasSearch ? searchQuery : "";
  const updateSearchText = (text: string) => {
    setPluginSearch(prev => {
      const base = prev.sourceKey === sourceKey ? prev : { sourceKey, text: "", query: "" };
      return { sourceKey, text, query: text.trim() ? base.query : "" };
    });
  };
  const submitPluginSearch = () => {
    const trimmed = searchText.trim();
    if (!trimmed || !hasSearch) return;
    setPluginSearch({ sourceKey, text: trimmed, query: trimmed });
  };
  const clearPluginSearch = () => {
    setPluginSearch({ sourceKey, text: "", query: "" });
  };
  const { tree, root, active, error: treeError, retry: retryTree, select: selectCategory } = useCategoryDirectory(
    hasCatalog ? current : undefined,
    getCategoryChoice,
    setCategoryChoice,
  );
  const resultsScroll = useRef<HTMLDivElement>(null);
  const searchResultsScroll = useRef<HTMLDivElement>(null);
  const activeCategoryKey = current ? `${current.meta.id}:${current.revision}:${active?.id ?? ""}` : "";
  const activeSearchKey = current && activeSearchQuery ? `${current.meta.id}:${current.revision}:${activeSearchQuery}` : "";

  useEffect(() => {
    if (!categoryLaunch || handledLaunchNonce.current === categoryLaunch.nonce) return;
    const targetPlugin = available.find(p => p.meta.id === categoryLaunch.pluginId);
    if (!targetPlugin) {
      if (pluginList.kind !== "loading") {
        handledLaunchNonce.current = categoryLaunch.nonce;
        clearCategoryLaunch();
      }
      return;
    }
    if (selected !== targetPlugin.meta.id) {
      setSelected(targetPlugin.meta.id);
      return;
    }
    if (currentId !== targetPlugin.meta.id) return;

    if (hasCatalog) {
      if (tree === null && !treeError) return;
      const matched = tree?.length ? resolveSourceCategoryTarget(tree, categoryLaunch, current) : null;
      if (matched) {
        setPluginSearch({ sourceKey, text: "", query: "" });
        selectCategory(matched.category);
        setLaunchFilters(matched.filters
          ? { categoryId: matched.category.id, values: matched.filters, nonce: categoryLaunch.nonce }
          : null);
      } else if (hasSearch) {
        setPluginSearch({ sourceKey, text: categoryLaunch.label, query: categoryLaunch.label });
        setLaunchFilters(null);
      }
      handledLaunchNonce.current = categoryLaunch.nonce;
      clearCategoryLaunch();
      return;
    }

    if (hasSearch) {
      setPluginSearch({ sourceKey, text: categoryLaunch.label, query: categoryLaunch.label });
      setLaunchFilters(null);
    }
    handledLaunchNonce.current = categoryLaunch.nonce;
    clearCategoryLaunch();
  }, [
    categoryLaunch,
    available,
    pluginList.kind,
    selected,
    currentId,
    current,
    hasCatalog,
    hasSearch,
    tree,
    treeError,
    sourceKey,
    selectCategory,
    clearCategoryLaunch,
  ]);

  useLayoutEffect(() => {
    if (resultsScroll.current) resultsScroll.current.scrollTop = 0;
  }, [activeCategoryKey]);

  useLayoutEffect(() => {
    if (searchResultsScroll.current) searchResultsScroll.current.scrollTop = 0;
  }, [activeSearchKey]);

  const hasResultBanner = Boolean(markError || undoEntry || contentEntries.length || (treeError && tree?.length));

  return <div className={"hpp-page hpp-category-page refined-page discovery-page" + (compact ? " refined-mobile" : "")}>
    <div className="category-page-body">
      {!current ? <>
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
          <CategorySourcePicker plugins={available} selectedId={currentId} onSelect={id => { setLaunchFilters(null); setSelected(id); }}/>
          <div className={`category-plugin-search${hasSearch ? "" : " is-settings-only"}`}>
            {hasSearch && (
              <form
                className="category-plugin-search-form"
                role="search"
                aria-label="当前插件搜索"
                onSubmit={event => {
                  event.preventDefault();
                  submitPluginSearch();
                }}
              >
                <GlassInput
                  size={compact ? "md" : "sm"}
                  data-theme={theme}
                  className="category-plugin-search-input w-full"
                  type="search"
                  aria-label="搜索当前插件"
                  placeholder="搜索当前插件…"
                  clearLabel="清除搜索"
                  enterKeyHint="search"
                  value={searchText}
                  onValueChange={updateSearchText}
                  onClear={clearPluginSearch}
                  onKeyDown={event => {
                    if (event.key === "Escape" && (searchText || searchQuery)) {
                      event.preventDefault();
                      event.stopPropagation();
                      clearPluginSearch();
                    }
                  }}
                  blur={6}
                  tint={theme === "dark" ? 0.62 : 0.82}
                  optics={FREETV_INPUT_OPTICS}
                />
              </form>
            )}
            {hasSearch ? (
              <IconButton
                size={compact ? "md" : "sm"}
                type="button"
                className="category-plugin-settings"
                aria-label="代理设置"
                title="代理设置"
                aria-haspopup="dialog"
                onClick={() => setProxyOpen(true)}
              >
                <ISettings size={15}/>
              </IconButton>
            ) : (
              <Button
                size={compact ? "md" : "sm"}
                className="category-plugin-settings-button"
                aria-label="代理设置"
                aria-haspopup="dialog"
                onClick={() => setProxyOpen(true)}
              >
                <ISettings size={15}/><span>代理设置</span>
              </Button>
            )}
          </div>
          {hasCatalog && tree && tree.length > 0 && root && <div className="refined-category-directory category-directory">
            <nav aria-label="分类目录">{tree.map(category => <button key={category.id}
              aria-pressed={!activeSearchQuery && root.id === category.id}
              onClick={() => {
                if (searchText || searchQuery) clearPluginSearch();
                selectCategory(category.children?.[0] || category);
                setLaunchFilters(null);
              }}>
              {category.label}
            </button>)}</nav>
          </div>}
        </aside>
        <div className="refined-category-results">
          {hasResultBanner && <div className="category-page-preamble">
            <Notice error={markError}/>
            {undoEntry && <div className="category-invalid-banner" role="status">
              <span>已将「{undoEntry.name}」设为无效</span>
              <div className="category-invalid-banner-actions">
                <Button size="sm" disabled={marking} onClick={() => void undoInvalid(undoEntry)}>撤销</Button>
                <IconButton size="sm" aria-label="关闭无效提示" onClick={() => setRecentInvalid(null)}><IClose size={16}/></IconButton>
              </div>
            </div>}
            {contentEntries.length > 0 && <nav className="hpp-content-entries" aria-label="其他内容">
              {contentEntries.map(([kind, , label, Icon]) =>
                <Button size="sm" key={kind} aria-label={label + " · " + current.meta.name} onClick={() => openContent!(kind, current.meta.id)}>
                  <span className="category-entry-icon"><Icon size={18}/></span><strong>{label}</strong><IChevR size={16}/>
                </Button>)}
            </nav>}
            {treeError && !!tree?.length && <div className="category-source-feedback">
              <Notice error={treeError}/>
              <div className="category-state-actions">
                <Button size="sm" onClick={retryTree}>重试</Button>
                <Button size="sm" disabled={marking} onClick={() => setDiagnosis({ plugin: current, context: { scene: "分类目录", error: treeError, onRetry: retryTree } })}>诊断</Button>
                <Button size="sm" className="danger" disabled={marking} onClick={() => void markInvalid(current)}>设为无效</Button>
              </div>
            </div>}
          </div>}
          {activeSearchQuery && (
            <div ref={searchResultsScroll} className="category-results-scroll hpp-scroll">
              <CategorySearchListing
                key={`${currentId}:${current.revision}`}
                plugin={current}
                query={activeSearchQuery}
                open={open}
                marking={marking}
                clearLabel={hasCatalog ? "返回分类" : "清除搜索"}
                onClear={clearPluginSearch}
                onDiagnose={context => setDiagnosis({ plugin: current, context })}
                onMarkInvalid={() => void markInvalid(current)}
              />
            </div>
          )}
          {!hasCatalog ? <div className="hpp-scroll" hidden={Boolean(activeSearchQuery)} inert={Boolean(activeSearchQuery)}><div className="hpp-content"><p className="hpp-muted">选择上方内容入口开始浏览。</p></div></div>
            : treeError && !tree?.length ? <div className="hpp-scroll" hidden={Boolean(activeSearchQuery)} inert={Boolean(activeSearchQuery)}><div className="hpp-content"><div className="category-source-feedback">
              <Notice error={treeError}/>
              <div className="category-state-actions">
                <Button size="sm" onClick={retryTree}>重试</Button>
                <Button size="sm" disabled={marking} onClick={() => setDiagnosis({ plugin: current, context: { scene: "分类目录", error: treeError, onRetry: retryTree } })}>诊断</Button>
                <Button size="sm" className="danger" disabled={marking} onClick={() => void markInvalid(current)}>设为无效</Button>
              </div>
            </div></div></div>
              : !tree ? <div className="category-results-scroll hpp-scroll" hidden={Boolean(activeSearchQuery)} inert={Boolean(activeSearchQuery)}><CategoryLoading label="正在加载分类"/></div>
                : !tree.length || !root || !active ? <div className="hpp-scroll" hidden={Boolean(activeSearchQuery)} inert={Boolean(activeSearchQuery)}><div className="hpp-content"><div className="category-source-feedback">
                  <p className="hpp-muted">片源暂未提供分类内容。</p>
                  <div className="category-state-actions">
                    <Button size="sm" disabled={marking} onClick={() => setDiagnosis({ plugin: current, context: { scene: "分类目录", error: "片源暂未提供分类内容", onRetry: retryTree } })}>诊断</Button>
                    <Button size="sm" className="danger" disabled={Boolean(marking)} onClick={() => void markInvalid(current)}>设为无效</Button>
                  </div>
                </div></div></div>
                  : <>
                    {!!root.children?.length && <nav className="hpp-category-tree category-children" aria-label="子分类" hidden={Boolean(activeSearchQuery)} inert={Boolean(activeSearchQuery)}>
                      {root.children.map(child => <Button size="sm" key={child.id} aria-pressed={active.id === child.id}
                        className={active.id === child.id ? "selected" : ""} onClick={() => { setLaunchFilters(null); selectCategory(child); }}>{child.label}</Button>)}
                    </nav>}
                    <div ref={resultsScroll} className="category-results-scroll hpp-scroll" hidden={Boolean(activeSearchQuery)} inert={Boolean(activeSearchQuery)}>
                      <CategoryListing key={`${currentId}:${current.revision}:${active.id}:${launchFilters?.categoryId === active.id ? launchFilters.nonce : ""}`} category={active} plugin={current} open={open} marking={marking}
                        initialFilters={launchFilters?.categoryId === active.id ? launchFilters.values : undefined}
                        onDiagnose={context => setDiagnosis({ plugin: current, context })}
                        onMarkInvalid={() => void markInvalid(current)}/>
                    </div>
                  </>}
        </div>
      </div>}
    </div>
    {proxyOpen && current && (
      <PluginProxyDialog
        key={current.meta.id}
        pluginId={current.meta.id}
        onClose={() => setProxyOpen(false)}
      />
    )}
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

function useCategoryDirectory(
  plugin: InstalledPlugin | undefined,
  remembered: (pluginId: string) => string | undefined,
  saveChoice: (pluginId: string, categoryId: string) => void,
) {
  const request = usePluginRequests();
  const sourceKey = plugin ? `${plugin.meta.id}:${plugin.revision}` : "";
  const [state, setState] = useState(() => ({
    sourceKey,
    tree: plugin ? (peekMetadata<Category[]>(plugin, "catalog.getCategories", {}) ?? null) : null,
    selected: plugin ? remembered(plugin.meta.id) : undefined,
    error: "",
    attempt: 0,
  }));

  const current = state.sourceKey === sourceKey ? state : {
    sourceKey,
    tree: plugin ? (peekMetadata<Category[]>(plugin, "catalog.getCategories", {}) ?? null) : null,
    selected: plugin ? remembered(plugin.meta.id) : undefined,
    error: "",
    attempt: 0,
  };
  if (state.sourceKey !== sourceKey) setState(current);

  useEffect(() => {
    if (!plugin) return;
    let live = true;
    const activeKey = `${plugin.meta.id}:${plugin.revision}`;
    const load = request.read<Category[]>(plugin, "catalog.getCategories", {}, current.attempt > 0,
      value => { if (live) setState(prev => prev.sourceKey === activeKey ? { ...prev, tree: value } : prev); });
    void load.then(result => {
      if (live) setState(prev => prev.sourceKey === activeKey ? { ...prev, tree: result } : prev);
    }).catch(failure => {
      if (live) setState(prev => prev.sourceKey === activeKey ? { ...prev, error: pluginError(failure) } : prev);
    });
    return () => { live = false; request.cancelAll(); };
  }, [sourceKey, current.attempt, plugin, request]);

  const tree = current.tree;
  const root = tree?.length
    ? tree.find(category => category.id === current.selected || category.children?.some(child => child.id === current.selected)) || tree[0]
    : undefined;
  const active = root ? (root.children?.find(child => child.id === current.selected) || root.children?.[0] || root) : undefined;

  const select = useCallback((category: Category) => {
    if (!plugin) return;
    saveChoice(plugin.meta.id, category.id);
    setState(prev => ({ ...prev, selected: category.id }));
  }, [plugin, saveChoice]);

  const retry = useCallback(() => {
    setState(prev => ({ ...prev, error: "", attempt: prev.attempt + 1 }));
  }, []);

  return { tree, root, active, error: current.error, retry, select };
}

export function CategoryLoading({ label }: { label: string }) {
  return <>
    <p className="hpp-muted category-loading-label" role="status">{label}</p>
    <div className="hpp-cards category-loading-cards" aria-hidden="true">
      {Array.from({ length: 6 }, (_, index) => <div key={index} className="category-loading-card">
        <div className="hpp-poster"/><span/><span/>
      </div>)}
    </div>
  </>;
}

export function CategoryListing({ category, plugin, open, marking, initialFilters, onDiagnose, onMarkInvalid }: {
  category: Category; plugin: InstalledPlugin; open: OpenMedia; marking: boolean; initialFilters?: Record<string, string[]>; onDiagnose: (context: SourceDiagnosisContext) => void; onMarkInvalid: () => void;
}) {
  const metadata = usePluginRequests();
  const [filters, setFilters] = useState(category.filters || []);
  const [sorts, setSorts] = useState(category.sorts || []);
  const [values, setValues] = useState<Record<string, string[]>>(() => initialFilters ?? {});
  const [sort, setSort] = useState("");
  const list = usePagedPlugin<MediaItem>({
    plugin, method: "catalog.list", args: { categoryId: category.id, filters: values, sort: sort || undefined },
  });
  useEffect(() => {
    if (!plugin.methods.includes("catalog.getFilters")) return;
    let live = true;
    const display = (result: { filters?: Filter[]; sorts?: FilterOption[] }) => {
      if (live) { setFilters(result.filters || []); setSorts(result.sorts || []); }
    };
    void metadata.read(plugin, "catalog.getFilters", { categoryId: category.id }, false, display)
      .then(display).catch(() => {});
    return () => { live = false; };
  }, [category.id, plugin.meta.id, metadata, plugin.methods]);
  return <section className="category-listing" aria-label={category.label}>
    <h2>{category.label}</h2>
    {(filters.length > 0 || sorts.length > 0) && (
      <div className="category-toolbar">
        <FilterControls filters={filters} values={values} change={setValues} sorts={sorts} sort={sort} onSortChange={setSort} tvMenuKey/>
        {!!sorts.length && <label className="category-sort-control"><span className="category-sort-label">排序</span><GlassNativeSelect aria-label="分类排序" value={sort} onChange={e => setSort(e.target.value)}>
          <option value="">默认</option>{sorts.map(option => <option key={option.id} value={option.id}>{option.label}</option>)}
        </GlassNativeSelect></label>}
      </div>
    )}
    <Notice error={list.error || list.warning}/>
    {list.error && <div className="category-state-actions">
      <Button size="sm" onClick={list.retry}>重试</Button>
      <Button size="sm" disabled={marking} onClick={() => onDiagnose({ scene: `分类 · ${category.label}`, error: list.error, onRetry: list.retry })}>诊断</Button>
      <Button size="sm" className="danger" disabled={marking} onClick={onMarkInvalid}>设为无效</Button>
    </div>}
    {list.busy && !list.page ? <CategoryLoading label="正在加载内容"/>
      : <MediaCards pluginId={plugin.meta.id} items={list.page?.items || []} open={item => open(plugin.meta.id, item.id, item)}/>}
    {list.page && !list.busy && !list.error && !list.page.items.length && <div className="category-source-feedback">
      <p className="hpp-muted">暂无内容</p>
      <div className="category-state-actions">
        <Button size="sm" disabled={marking} onClick={() => onDiagnose({ scene: `分类 · ${category.label}`, error: "暂无内容", onRetry: list.refresh })}>诊断</Button>
        <Button size="sm" className="danger" disabled={marking} onClick={onMarkInvalid}>设为无效</Button>
      </div>
    </div>}
    {list.page && (list.page.items.length > 0 || list.page.next != null) &&
      <PageLoadMore next={list.page.next} busy={list.busy} error={list.error} more={list.more}/>}
  </section>;
}

function CategorySearchListing({
  plugin,
  query,
  open,
  marking,
  clearLabel,
  onClear,
  onDiagnose,
  onMarkInvalid,
}: {
  plugin: InstalledPlugin;
  query: string;
  open: OpenMedia;
  marking: boolean;
  clearLabel: string;
  onClear: () => void;
  onDiagnose: (context: SourceDiagnosisContext) => void;
  onMarkInvalid: () => void;
}) {
  const metadata = usePluginRequests();
  const [filters, setFilters] = useState<Filter[]>([]);
  const [values, setValues] = useState<Record<string, string[]>>({});
  const scopeKey = `${plugin.meta.id}:${plugin.revision}`;
  const { run, submit, more, retry } = useSearchResults([plugin], scopeKey);

  useEffect(() => {
    if (!plugin.methods.includes("search.getFilters")) {
      setFilters([]);
      setValues({});
      return;
    }
    let live = true;
    void metadata.readSearch<Filter[]>(plugin, "search.getFilters", {})
      .then(result => { if (live) setFilters(result); })
      .catch(() => {});
    return () => { live = false; };
  }, [plugin, metadata]);

  useEffect(() => {
    submit(query, values);
  }, [query, values, scopeKey]);

  const source = run?.sources.get(plugin.meta.id);
  const page = source?.kind === "ready" ? source.page : null;
  const pagination = source?.kind === "ready" ? source.pagination : null;
  const loadingFirst = !source || source.kind === "queued" || source.kind === "loading";
  const loadingMore = pagination?.kind === "queued" || pagination?.kind === "loading";
  const error = source?.kind === "failed" ? source.message : pagination?.kind === "failed" ? pagination.message : "";

  return (
    <section className="category-listing category-search-listing" aria-label={`搜索 ${query}`}>
      <div className="category-search-heading">
        <h2>搜索 · {query}</h2>
        <Button size="sm" onClick={onClear}>{clearLabel}</Button>
      </div>
      {filters.length > 0 && (
        <div className="category-toolbar">
          <FilterControls filters={filters} values={values} change={setValues} tvMenuKey/>
        </div>
      )}
      {error && (
        <div className="category-source-feedback">
          {!page && <p className="hpp-muted">搜索失败</p>}
          <div className="category-state-actions">
            <Button size="sm" onClick={() => retry(plugin.meta.id)}>重试</Button>
            <Button size="sm" disabled={marking} onClick={() => onDiagnose({ scene: `分类搜索 · ${query}`, error, onRetry: () => retry(plugin.meta.id) })}>诊断</Button>
            <Button size="sm" className="danger" disabled={marking} onClick={onMarkInvalid}>设为无效</Button>
          </div>
        </div>
      )}
      {loadingFirst && !page ? <CategoryLoading label="正在搜索"/>
        : <MediaCards pluginId={plugin.meta.id} items={page?.items || []} open={item => open(plugin.meta.id, item.id, item)}/>}
      {page && !loadingFirst && !error && !page.items.length && (
        <div className="category-source-feedback">
          <p className="hpp-muted">没有找到相关内容</p>
          <div className="category-state-actions">
            <Button size="sm" onClick={onClear}>{clearLabel}</Button>
            <Button size="sm" disabled={marking} onClick={() => onDiagnose({ scene: `分类搜索 · ${query}`, error: "没有找到相关内容", onRetry: () => submit(query, values) })}>诊断</Button>
            <Button size="sm" className="danger" disabled={marking} onClick={onMarkInvalid}>设为无效</Button>
          </div>
        </div>
      )}
      {page && (page.items.length > 0 || page.next != null) && (
        <PageLoadMore next={page.next} busy={loadingMore} error={error} more={() => error ? retry(plugin.meta.id) : more(plugin.meta.id)}/>
      )}
    </section>
  );
}
const AGGREGATE_TAB = ":all";

export function PluginSearch({open,manage,active,initialQuery}:{open:OpenMedia;manage:()=>void;active:boolean;initialQuery?:string}) {
  const { glassEnabled, theme } = useGlassPreferences();
  const { searchLaunch, clearSearchLaunch } = useStore();
  const { discoverySources, prefs, pluginList } = useHost();
  const metadata = usePluginRequests(), suggestRequest = usePluginRequests();
  const [query,setQuery]=useState(""),[tab,setTab]=useState(AGGREGATE_TAB),[choice,setChoice]=useState<readonly SearchHit[]|null>(null);
  const [suggest,setSuggest]=useState<string[]>([]),[trending,setTrending]=useState<Record<string,string[]>>({});
  const [filters,setFilters]=useState<Filter[]>([]),[values,setValues]=useState<Record<string,string[]>>({});
  const [viewMode,setViewMode]=useState<"grid"|"detail">("grid");
  const [showScope,setShowScope]=useState(!compact),inputRef=useRef<HTMLInputElement>(null);
  const initialIntent = useRef({ value: initialQuery, pending: initialQuery });
  const handledSearchNonce = useRef<string | null>(null);
  const scopeId = useId();
  const [history,setHistory]=useState<string[]>(()=>{try{const saved=JSON.parse(localStorage.getItem("hpp.searchHistory")||"[]");return Array.isArray(saved)?[...new Set<string>(saved.filter((v:unknown):v is string=>typeof v==="string"&&!!v.trim()))].slice(0,20):[];}catch{return [];}});
  useEffect(()=>{try{localStorage.setItem("hpp.searchHistory",JSON.stringify(history));}catch{/* Search remains usable if storage is unavailable. */}},[history]);
  useEffect(()=>{if(!/Android|iPhone|iPad/i.test(navigator.userAgent))inputRef.current?.focus();},[]);

  const available=discoverySources.filter(p=>p.methods.includes("search.search")),chosen=prefs.searchMode==="all"?available:prefs.searchIds.flatMap(id=>available.find(p=>p.meta.id===id)||[]).slice(0,prefs.searchMode==="single"?1:undefined);
  const scopeKey = JSON.stringify([prefs.searchMode, chosen.map(plugin => [plugin.meta.id, plugin.revision])]);
  const { run, submit, more, retry, clear: clearResults } = useSearchResults(chosen, scopeKey);
  const submitted = run?.query ?? "";
  const hasSources = chosen.length > 0;
  const searchSources = Object.fromEntries(chosen.map(plugin => [plugin.meta.id, plugin]));
  useEffect(()=>{let live=true;setTrending({});const queue=chosen.filter(p=>p.methods.includes("search.trending")).slice(0,compact?6:12);const worker=async()=>{while(live){const p=queue.shift();if(!p)return;await metadata.readSearch<string[]>(p,"search.trending",{}).then(r=>{if(live)setTrending(old=>({...old,[p.meta.id]:r}));}).catch(()=>{});}};void Promise.all(Array.from({length:Math.min(2,queue.length)},worker));return()=>{live=false;};},[scopeKey]);
  useEffect(()=>{let live=true;setFilters([]);setValues({});const p=prefs.searchMode==="single"?chosen[0]:undefined;if(p?.methods.includes("search.getFilters"))void metadata.readSearch<Filter[]>(p,"search.getFilters",{}).then(r=>{if(live)setFilters(r);}).catch(()=>{});return()=>{live=false;};},[scopeKey]);
  useEffect(()=>{let live=true;setSuggest([]);const p=prefs.searchMode==="single"?chosen[0]:undefined;const timer=window.setTimeout(()=>{if(query.trim()&&p?.methods.includes("search.suggest"))void suggestRequest.readSearch<string[]>(p,"search.suggest",{query}).then(r=>{if(live)setSuggest(r);}).catch(()=>{});},300);return()=>{live=false;clearTimeout(timer);suggestRequest.cancelAll();};},[query,scopeKey]);
  useEffect(() => {
    setChoice(null);
    setTab(prefs.searchMode === "all" ? AGGREGATE_TAB : chosen[0]?.meta.id ?? AGGREGATE_TAB);
  }, [scopeKey]);
  const search = (term = query, searchFilters = values) => {
    const trimmed = term.trim();
    if (!trimmed) return;
    initialIntent.current.pending = undefined;
    if (!hasSources || !active) return;
    setQuery(trimmed);
    setHistory(old => [trimmed, ...old.filter(entry => entry !== trimmed)].slice(0, 20));
    setChoice(null);
    setSuggest([]);
    submit(trimmed, searchFilters);
  };
  useEffect(() => {
    if (initialIntent.current.value !== initialQuery) initialIntent.current = { value: initialQuery, pending: initialQuery };
    const term = initialIntent.current.pending;
    if (!term || !hasSources || !active) return;
    let live = true;
    // StrictMode replays mount effects before a route can consume its initial search.
    queueMicrotask(() => {
      if (live && initialIntent.current.pending === term) search(term);
    });
    return () => { live = false; };
  }, [initialQuery, hasSources, active]);
  useEffect(() => {
    if (!searchLaunch || handledSearchNonce.current === searchLaunch.nonce || !hasSources || !active) return;
    let live = true;
    queueMicrotask(() => {
      if (!live || handledSearchNonce.current === searchLaunch.nonce) return;
      handledSearchNonce.current = searchLaunch.nonce;
      search(searchLaunch.query);
      clearSearchLaunch();
    });
    return () => { live = false; };
  }, [searchLaunch, hasSources, active, clearSearchLaunch]);
  const changeFilters = (next: Record<string, string[]>) => {
    setValues(next);
    if (submitted && JSON.stringify(next) !== JSON.stringify(values)) search(submitted, next);
  };
  const sourceResult = (id: string) => run?.sources.get(id);
  const pending = (source: SearchSourceResult | undefined) => source?.kind === "queued" || source?.kind === "loading";
  const paging = (source: SearchSourceResult | undefined) => source?.kind === "ready"
    && (source.pagination.kind === "queued" || source.pagination.kind === "loading");
  const resultSources = chosen.filter(({ meta: { id } }) => {
    const source = sourceResult(id);
    return pending(source) || paging(source) || source?.kind === "ready" && source.page.items.length > 0;
  });
  const activeTab = chosen.length > 1 && !resultSources.some(plugin => plugin.meta.id === tab) ? AGGREGATE_TAB : tab;
  const aggregate = activeTab === AGGREGATE_TAB;
  const selectedSource = sourceResult(activeTab);
  const visibleGroups = aggregate ? run?.groups ?? [] : selectedSource?.kind === "ready"
    ? selectedSource.page.items.map(item => {
      const hit = { pluginId: activeTab, item };
      return { key: searchHitKey(hit), hits: [hit] };
    }) : [];
  const activeSources = aggregate ? chosen : chosen.filter(plugin => plugin.meta.id === activeTab);
  const loading = activeSources.some(({ meta: { id } }) => pending(sourceResult(id)) || paging(sourceResult(id)));
  const allFailed = activeSources.length > 0 && activeSources.every(({ meta: { id } }) => sourceResult(id)?.kind === "failed");
  const submitting = run !== null && query.trim() === submitted && run.completed < run.sources.size;
  const popularSources = chosen.filter(plugin => trending[plugin.meta.id]?.length);
  const resetSearch = useCallback(() => {
    initialIntent.current.pending = undefined;
    clearResults();
    suggestRequest.cancelAll();
    setQuery("");
    setChoice(null);
    setSuggest([]);
  }, [clearResults, suggestRequest]);
  useLayoutEffect(() => {
    if (!active) resetSearch();
  }, [active, resetSearch]);
  const clear = () => { resetSearch(); inputRef.current?.focus(); };
  const openGroup=(group:readonly SearchHit[])=>group.length>1?setChoice(group):open(group[0].pluginId,group[0].item.id,group[0].item);
  return <div className={"refined-page refined-search discovery-page legacy-search-page absolute inset-0 bg-bg flex flex-col"+(compact?" refined-mobile":"")}>
    <div className="refined-search-console">
      <form className="hpp-search legacy-search-form hg-search-bar" data-glass-host={glassEnabled ? "" : undefined} onSubmit={e=>{e.preventDefault();if(submitting)return;search();inputRef.current?.blur();}}>
        {glassEnabled && <GlassLayer material="clear" blur={8} tint={theme === "dark" ? 0.62 : 0.82} swell={false} optics={FREETV_INPUT_OPTICS}/>}
        <input ref={inputRef} aria-label="搜索所有插件" placeholder="搜索作品、作者、题材…" enterKeyHint="search"
          value={query} onChange={e=>setQuery(e.target.value)}/>
        {query && <IconButton size="sm" className="search-clear" aria-label="清除搜索" onClick={clear}><IClose size={16}/></IconButton>}
        <Button variant="primary" className="refined-search-submit" type="submit" aria-label="搜索"
          aria-disabled={submitting || undefined} aria-busy={submitting || undefined} disabled={!query.trim() || !chosen.length}>
          {submitting ? <span className="spinner search-submit-spinner" aria-hidden="true"/> : <ISearch size={17}/>}
          <span className="search-submit-label">{submitting ? "搜索中…" : "搜索"}</span>
        </Button>
      </form>
      <Button className="search-console-scope" aria-label="来源与筛选" aria-expanded={showScope} aria-controls={scopeId}
        onClick={() => setShowScope(value => !value)}><ISettings size={17}/><span>来源与筛选</span></Button>
    </div>
    {compact && <Button size="sm" className="search-scope-trigger" aria-expanded={showScope} aria-controls={scopeId}
      onClick={() => setShowScope(value => !value)}>
      <ISettings size={16}/><span>搜索范围</span>{pluginList.kind === "ready" && <strong>{prefs.searchMode === "all" ? "全部" : "已选"} {chosen.length} 个来源</strong>}<IChevronDown size={14}/>
    </Button>}
    <div className={"refined-search-scroll flex-1 min-h-0 scroll-y px-4 pb-6"+(showScope?" scope-open":"")}>
      <Panel as="section" aria-label="搜索范围" id={scopeId} className={`refined-scope${showScope ? " is-open" : ""}`}>
        <SearchScope sources={available} chosen={chosen}/>
        {!!filters.length && <FilterControls filters={filters} values={values} change={changeFilters}/>}
        {(available.length > 0 || !!submitted) && <Button className="search-scope-manage" onClick={manage}><ICpu size={15}/>管理插件</Button>}
      </Panel>
      <div className="refined-search-results">
      {!!suggest.length&&query!==submitted&&<div className="flex flex-wrap gap-2 mb-3" aria-label="搜索建议">{suggest.map(s=><Button size="sm" className="rounded-(--r-ctl) text-xs" key={s} onClick={()=>search(s)}>{s}</Button>)}</div>}
      {!run?<div className="refined-search-idle"><div className="refined-search-recents">
        {!!history.length && <section aria-label="搜索历史">
          <div className="search-shortcut-heading"><h2><IHist size={17}/>搜索历史</h2><Button size="sm" onClick={() => setHistory([])}>清空</Button></div>
          <div className="search-shortcuts">{history.map(term => <Button size="sm" key={term} onClick={() => search(term)}>{term}</Button>)}</div>
        </section>}
        {!!popularSources.length && <section aria-label="热门搜索">
          <div className="search-shortcut-heading"><h2><IFireF size={17}/>热门搜索</h2></div>
          {popularSources.map(plugin => <div className="search-trending-source" key={plugin.meta.id}>
            <h3>{plugin.meta.name}</h3>
            <div className="search-shortcuts">{trending[plugin.meta.id].map(term => <Button size="sm" key={term} onClick={() => search(term)}>{term}</Button>)}</div>
          </div>)}
        </section>}
        </div><aside className="refined-search-sources">
          {!available.length ? <EmptySources manage={manage}/> : <>
            <div className="refined-section-heading"><h2>参与搜索的来源</h2>{!showScope && <Button size="sm" onClick={manage}>管理插件<IChevR size={14}/></Button>}</div>
            {chosen.length ? <ul className="refined-source-list">{chosen.slice(0, 40).map(plugin => <li className="refined-source-row" key={plugin.meta.id}>
              <span className="refined-glyph" aria-hidden="true"><ISource size={20}/></span>
              <span className="refined-source-identity"><strong>{plugin.meta.name}</strong><small>v{plugin.meta.version}</small></span>
              <ICheck className="refined-source-check" size={15}/>
            </li>)}{chosen.length > 40 && <li className="refined-source-row"><span className="refined-source-identity"><small>还有 {chosen.length - 40} 个已启用来源</small></span></li>}</ul> : <p className="search-sources-hint">请在搜索范围中选择片源。</p>}
          </>}
      </aside></div>:<>
        {chosen.length > 1 && resultSources.length > 0 && <SourceStrip label="搜索结果来源" selectedId={activeTab}
          items={[{ id: AGGREGATE_TAB, label: "全部" }, ...resultSources.map(plugin => {
            const id = plugin.meta.id;
            const source = sourceResult(id);
            const detail = source?.kind === "ready" && !paging(source) ? source.page.items.length : "加载中";
            return { id, label: plugin.meta.name, detail: "· " + detail };
          })]}
          onSelect={id => { setTab(id); setChoice(null); }}/>}
        <div className="refined-results-toolbar">
          <div className="search-result-summary" aria-live="polite">「<strong>{submitted}</strong>」共 {visibleGroups.length} 条结果 · <span>已搜索 {run.completed}/{run.sources.size} 个来源</span></div>
          <SegmentedControl className="refined-view-toggle" label="结果显示方式" value={viewMode} onChange={setViewMode}
            options={[{ value: "grid", label: <><IGrid size={15}/>海报网格</> }, { value: "detail", label: <><IList size={15}/>详细卡片</> }]} />
        </div>
        {choice?<Panel className="hpp-source-choice legacy-search-options"><div className="flex items-center justify-between mb-3"><h2 className="text-sm font-bold">选择内容来源</h2><Button size="sm" onClick={()=>setChoice(null)} className="text-primary text-xs">关闭</Button></div>{choice.map(h=>{
          const plugin = searchSources[h.pluginId];
          return plugin && <Button className="search-source-choice" key={h.pluginId+h.item.id} onClick={()=>open(h.pluginId,h.item.id,h.item)}>
            <span>{plugin.meta.name} · {h.item.title}</span><SourceTypeLabel type={sourceType(plugin)}/>
          </Button>;
        })}</Panel>:
          <SearchPosters viewMode={viewMode} groups={visibleGroups} plugins={searchSources} open={openGroup}/>}
        {!visibleGroups.length&&(loading?<div className="flex justify-center py-12"><div className="w-8 h-8 spinner" aria-label="正在搜索"/></div>:<div className="py-12 text-center text-mut"><ISearch size={26} className="mx-auto mb-3"/><p className="text-sm">{allFailed ? "搜索失败" : "没有找到相关内容"}</p>{!allFailed&&<p className="text-xs text-dim mt-2">换个关键词或片源试试</p>}</div>)}
        {activeSources.map(({ meta: { id, name } }) => {
          const source = run.sources.get(id);
          const pagination = source?.kind === "ready" ? source.pagination : null;
          const failed = source?.kind === "failed" || pagination?.kind === "failed";
          const next = source?.kind === "ready" ? source.page.next : null;
          if (!failed && next == null) return null;
          return <section key={id}>
            {failed && <Button size="sm" className="text-primary text-xs" onClick={() => retry(id)}>{aggregate ? `重试 ${name}` : "重试"}</Button>}
            {next != null && <PageLoadMore next={next} busy={paging(source)} error={pagination?.kind === "failed" ? "failed" : ""} more={() => failed ? retry(id) : more(id)} label={`加载更多 · ${name}`} auto={!aggregate}/>}
          </section>;
        })}
      </>}</div>
    </div>
  </div>;
}
