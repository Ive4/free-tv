import { isAndroidTv, isMobile } from "../environment";
import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
const compact = isMobile && !isAndroidTv;
import { Button, GlassNativeSelect, IconButton, Panel, SegmentedControl } from "../components/ui";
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
import { useSearchResults, type SearchSourceResult } from "./useSearchResults";
import { ICpu, IGrid, IChevR, ISearch, IClose, ISettings, IFireF, IFileText, IList, ITheater, ICheck, IChevronDown, IHist, ISource } from "../icons";
import { GlassLayer } from "../components/liquid-glass/glass-layer";
import { FREETV_INPUT_OPTICS, useGlassPreferences } from "../components/liquidGlassSupport";
import "./discovery.css";

// Cache fulfilled metadata only. A view owns its in-flight request and may cancel it.

export type OpenMedia = (pluginId:string,mediaId:string,item?:MediaItem)=>void;
export function BrowseFrame({title,children,tools,className=""}:{title:string;children:React.ReactNode;tools?:React.ReactNode;className?:string}) {
  return <div className={`hpp-page ${className}`}><header className="hpp-header"><div><h1>{title}</h1></div><div className="hpp-header-tools">{tools}</div></header><div className="hpp-scroll"><div className="hpp-content">{children}</div></div></div>;
}
export function Notice({error}:{error:string}){return error?<p role="alert" className="hpp-error">{error}</p>:null;}
function EmptySources({ manage }: { manage: () => void }) {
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
let pendingCategoryUndo: RecentManualInvalid | null = null;

async function setManualInvalidAvailability(mode: "manualInvalid" | "manualUndo", target: { id: string; revision: string }) {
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

export function FilterControls({filters,values,change}:{filters:Filter[];values:Record<string,string[]>;change:(v:Record<string,string[]>)=>void}) {
  return <div className="hpp-filters browse-filters">{filters.map(f=><fieldset key={f.id}><legend>{f.label}</legend>{f.options.map(o=>{const checked=(values[f.id]||[]).includes(o.id);return <label key={o.id} className={checked?"is-checked":undefined}><input type={f.multiple?"checkbox":"radio"} name={`filter-${f.id}`} checked={checked} onChange={e=>change({...values,[f.id]:f.multiple?e.target.checked?[...(values[f.id]||[]),o.id]:(values[f.id]||[]).filter(id=>id!==o.id):[o.id]})}/>{o.label}</label>;})}<Button size="sm" aria-pressed={!values[f.id]?.length} onClick={()=>change({...values,[f.id]:[]})}>不限</Button></fieldset>)}</div>;
}
export function PluginCategory({ open, manage, openContent }: {
  open: OpenMedia;
  manage: (focusId?: string) => void;
  openContent?: (kind: "live" | "articles" | "feed", pluginId: string) => void;
}) {
  const { plugins, discoverySources, reload } = useHost();
  const [selected, setSelected] = useState("");
  const [recentInvalid, setRecentInvalid] = useState<RecentManualInvalid | null>(() => pendingCategoryUndo);
  const [marking, setMarking] = useState(false);
  const [markError, setMarkError] = useState("");
  const [diagnosis, setDiagnosis] = useState<{ plugin: InstalledPlugin; context: SourceDiagnosisContext } | null>(null);
  const categoryChoices = useRef(new Map<string, string>());
  const available = discoverySources.filter(p => ["catalog.getCategories", "live.resolve", "articles.list", "feed.list"]
    .some(method => p.methods.includes(method)));
  const current = available.find(p => p.meta.id === selected) || available[0];
  const currentId = current?.meta.id || "";
  useEffect(() => { setSelected(currentId); }, [currentId]);
  useEffect(() => { setMarkError(""); setDiagnosis(null); }, [currentId]);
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
  const { tree, root, active, error: treeError, retry: retryTree, select: selectCategory } = useCategoryDirectory(
    hasCatalog ? current : undefined,
    id => categoryChoices.current.get(id),
    (pluginId, categoryId) => categoryChoices.current.set(pluginId, categoryId),
  );
  const resultsScroll = useRef<HTMLDivElement>(null);
  const activeCategoryKey = current ? `${current.meta.id}:${current.revision}:${active?.id ?? ""}` : "";

  useLayoutEffect(() => {
    if (resultsScroll.current) resultsScroll.current.scrollTop = 0;
  }, [activeCategoryKey]);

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
          <CategorySourcePicker plugins={available} selectedId={currentId} onSelect={setSelected}/>
          {hasCatalog && tree && tree.length > 0 && root && <div className="refined-category-directory category-directory">
            <h2>分类目录</h2>
            <nav aria-label="分类目录">{tree.map(category => <button key={category.id}
              aria-pressed={root.id === category.id} onClick={() => selectCategory(category.children?.[0] || category)}>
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
                <Button size="sm" onClick={retryTree}>重试分类</Button>
                <Button size="sm" disabled={marking} onClick={() => setDiagnosis({ plugin: current, context: { scene: "分类目录", error: treeError, onRetry: retryTree } })}>诊断</Button>
                <Button size="sm" className="danger" disabled={marking} onClick={() => void markInvalid(current)}>设为无效片源</Button>
              </div>
            </div>}
          </div>}
          {!hasCatalog ? <div className="hpp-scroll"><div className="hpp-content"><p className="hpp-muted">选择上方内容入口开始浏览。</p></div></div>
            : treeError && !tree?.length ? <div className="hpp-scroll"><div className="hpp-content"><div className="category-source-feedback">
              <Notice error={treeError}/>
              <div className="category-state-actions">
                <Button size="sm" onClick={retryTree}>重试分类</Button>
                <Button size="sm" disabled={marking} onClick={() => setDiagnosis({ plugin: current, context: { scene: "分类目录", error: treeError, onRetry: retryTree } })}>诊断</Button>
                <Button size="sm" className="danger" disabled={marking} onClick={() => void markInvalid(current)}>设为无效片源</Button>
              </div>
            </div></div></div>
              : !tree ? <div className="category-results-scroll hpp-scroll"><CategoryLoading label="正在加载分类"/></div>
                : !tree.length || !root || !active ? <div className="hpp-scroll"><div className="hpp-content"><div className="category-source-feedback">
                  <p className="hpp-muted">片源暂未提供分类内容。</p>
                  <div className="category-state-actions">
                    <Button size="sm" disabled={marking} onClick={() => setDiagnosis({ plugin: current, context: { scene: "分类目录", error: "片源暂未提供分类内容", onRetry: retryTree } })}>诊断</Button>
                    <Button size="sm" className="danger" disabled={marking} onClick={() => void markInvalid(current)}>设为无效片源</Button>
                  </div>
                </div></div></div>
                  : <>
                    {!!root.children?.length && <nav className="hpp-category-tree category-children" aria-label="子分类">
                      {root.children.map(child => <Button size="sm" key={child.id} aria-pressed={active.id === child.id}
                        className={active.id === child.id ? "selected" : ""} onClick={() => selectCategory(child)}>{child.label}</Button>)}
                    </nav>}
                    <div ref={resultsScroll} className="category-results-scroll hpp-scroll">
                      <CategoryListing key={`${currentId}:${current.revision}:${active.id}`} category={active} plugin={current} open={open} marking={marking}
                        onDiagnose={context => setDiagnosis({ plugin: current, context })}
                        onMarkInvalid={() => void markInvalid(current)}/>
                    </div>
                  </>}
        </div>
      </div>}
    </div>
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

function CategoryLoading({ label }: { label: string }) {
  return <>
    <p className="hpp-muted category-loading-label" role="status">{label}</p>
    <div className="hpp-cards category-loading-cards" aria-hidden="true">
      {Array.from({ length: 6 }, (_, index) => <div key={index} className="category-loading-card">
        <div className="hpp-poster"/><span/><span/>
      </div>)}
    </div>
  </>;
}

function CategoryListing({ category, plugin, open, marking, onDiagnose, onMarkInvalid }: {
  category: Category; plugin: InstalledPlugin; open: OpenMedia; marking: boolean; onDiagnose: (context: SourceDiagnosisContext) => void; onMarkInvalid: () => void;
}) {
  const metadata = usePluginRequests();
  const [filters, setFilters] = useState(category.filters || []);
  const [sorts, setSorts] = useState(category.sorts || []);
  const [values, setValues] = useState<Record<string, string[]>>({});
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
    <FilterControls filters={filters} values={values} change={setValues}/>
    {!!sorts.length && <label>排序 <GlassNativeSelect aria-label="分类排序" value={sort} onChange={e => setSort(e.target.value)}>
      <option value="">默认</option>{sorts.map(option => <option key={option.id} value={option.id}>{option.label}</option>)}
    </GlassNativeSelect></label>}
    <Notice error={list.error || list.warning}/>
    {list.error && <div className="category-state-actions">
      <Button size="sm" onClick={list.retry}>重试分类</Button>
      <Button size="sm" disabled={marking} onClick={() => onDiagnose({ scene: `分类 · ${category.label}`, error: list.error, onRetry: list.retry })}>诊断</Button>
      <Button size="sm" className="danger" disabled={marking} onClick={onMarkInvalid}>设为无效片源</Button>
    </div>}
    {list.busy && !list.page ? <CategoryLoading label="正在加载内容"/>
      : <MediaCards pluginId={plugin.meta.id} items={list.page?.items || []} open={item => open(plugin.meta.id, item.id, item)}/>}
    {list.page && !list.busy && !list.error && !list.page.items.length && <div className="category-source-feedback">
      <p className="hpp-muted">暂无内容</p>
      <div className="category-state-actions">
        <Button size="sm" disabled={marking} onClick={() => onDiagnose({ scene: `分类 · ${category.label}`, error: "暂无内容", onRetry: list.refresh })}>诊断</Button>
        <Button size="sm" className="danger" disabled={marking} onClick={onMarkInvalid}>设为无效片源</Button>
      </div>
    </div>}
    {list.page && (list.page.items.length > 0 || list.page.next != null) &&
      <PageLoadMore next={list.page.next} busy={list.busy} error={list.error} more={list.more}/>}
  </section>;
}
const AGGREGATE_TAB = ":all";

export function PluginSearch({open,manage,active,initialQuery}:{open:OpenMedia;manage:()=>void;active:boolean;initialQuery?:string}) {
  const { glassEnabled, theme } = useGlassPreferences();
  const { discoverySources, prefs, pluginList } = useHost();
  const metadata = usePluginRequests(), suggestRequest = usePluginRequests();
  const [query,setQuery]=useState(""),[tab,setTab]=useState(AGGREGATE_TAB),[choice,setChoice]=useState<readonly SearchHit[]|null>(null);
  const [suggest,setSuggest]=useState<string[]>([]),[trending,setTrending]=useState<Record<string,string[]>>({});
  const [filters,setFilters]=useState<Filter[]>([]),[values,setValues]=useState<Record<string,string[]>>({});
  const [viewMode,setViewMode]=useState<"grid"|"detail">("grid");
  const [showScope,setShowScope]=useState(!compact),inputRef=useRef<HTMLInputElement>(null);
  const initialIntent = useRef({ value: initialQuery, pending: initialQuery });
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
  useEffect(()=>{let live=true;setTrending({});for(const p of chosen)if(p.methods.includes("search.trending"))void metadata.readSearch<string[]>(p,"search.trending",{}).then(r=>{if(live)setTrending(old=>({...old,[p.meta.id]:r}));}).catch(()=>{});return()=>{live=false;};},[scopeKey]);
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
      <Button className="search-console-scope" aria-label="搜索来源与筛选" aria-expanded={showScope} aria-controls={scopeId}
        onClick={() => setShowScope(value => !value)}><ISettings size={17}/><span>搜索来源与筛选</span></Button>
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
            {chosen.length ? <ul className="refined-source-list">{chosen.map(plugin => <li className="refined-source-row" key={plugin.meta.id}>
              <span className="refined-glyph" aria-hidden="true"><ISource size={20}/></span>
              <span className="refined-source-identity"><strong>{plugin.meta.name}</strong><small>v{plugin.meta.version}</small></span>
              <ICheck className="refined-source-check" size={15}/>
            </li>)}</ul> : <p className="search-sources-hint">请在搜索范围中选择片源。</p>}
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
        {choice?<Panel className="hpp-source-choice legacy-search-options"><div className="flex items-center justify-between mb-3"><h2 className="text-sm font-bold">选择内容来源</h2><Button size="sm" onClick={()=>setChoice(null)} className="text-primary text-xs">返回搜索</Button></div>{choice.map(h=>{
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
          const message = source?.kind === "failed" ? source.message : pagination && "message" in pagination ? pagination.message : "";
          const next = source?.kind === "ready" ? source.page.next : null;
          if (!message && next == null) return null;
          return <section key={id}>
            <Notice error={message}/>
            {failed && <Button size="sm" className="text-primary text-xs" onClick={() => retry(id)}>{aggregate ? `重试 ${name}` : "重试搜索"}</Button>}
            {next != null && <PageLoadMore next={next} busy={paging(source)} error={message} more={() => failed ? retry(id) : more(id)} label={`加载更多 · ${name}`} auto={!aggregate}/>}
          </section>;
        })}
      </>}</div>
    </div>
  </div>;
}
