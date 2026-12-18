import { isMobile } from "../environment";
import { useEffect, useLayoutEffect, useRef, useState, type MouseEventHandler } from "react";
import { registerBackHandler } from "../back";
import LoadingStatus from "../components/LoadingStatus";
import { Button, IconButton, SegmentedControl } from "../components/ui";
import { IClose, IGrid, IPlayF } from "../icons";
import { libraryKey, useHost, type LibraryEntry, type LocalProgress } from "./HostContext";
import { pluginError, type InstalledPlugin } from "./client";
import type { Category, MediaItem, Page, Section } from "./protocol";
import { usePluginRequests } from "./usePluginRequests";
import PluginMediaDetail from "./PluginMediaDetail";
import PluginListFeedback from "./PluginListFeedback";
import { Notice, type OpenMedia } from "./BrowsePages";
import { useStore } from "../store";
import { usePreparedAssets } from './MediaCards';
import CoverImage from "../components/CoverImage";
import { contentSnapshot, metadataCacheGeneration, readMetadata } from './metadataCache';
import { fmtTime } from "../format";
import { GlassButton } from "../components/liquid-glass/glass-button";
import { GlassCard } from "../components/liquid-glass/glass-card";
import { FREETV_DIALOG_OPTICS, FREETV_MEDIA_OPTICS, useGlassPreferences } from "../components/liquidGlassSupport";
import "./cinema-home.css";

type QueueItem = { plugin: InstalledPlugin; item: MediaItem };
export type SourcePickerOpening = "pointer" | "keyboard" | null;
type SourcePage = { method: string; args: Record<string, unknown>; cursor?: string; done: boolean; seen: Set<string> };
type HomePage = Page<MediaItem> | Page<Section>;
const homeItems = (page: HomePage) => page.items.flatMap<MediaItem>(item => "items" in item ? item.items : [item]);
const shuffle = <T,>(items: T[]) => {
  const result = [...items];
  for (let i = result.length - 1; i > 0; i--) { const j = Math.floor(Math.random() * (i + 1)); [result[i], result[j]] = [result[j], result[i]]; }
  return result;
};

const HOME_WAVE_SIZE = isMobile ? 4 : 6;
const HOME_CONCURRENCY = isMobile ? 2 : 3;

export const playbackSources = (sources: InstalledPlugin[]) => sources.filter(p => p.methods.includes("media.resolvePlayback") && ["feed.list", "home.getSections", "catalog.list"].some(m => p.methods.includes(m)));

export default function ImmersiveHome(props: { open: OpenMedia; manage: () => void; settings: () => void; active?: boolean }) {
  const { prefs, sources, discoverySources, pluginList, reload, library, plugins } = useHost();
  const app = useStore();
  const [started, setStarted] = useState(false);
  const [selecting, setSelecting] = useState<SourcePickerOpening>(null);
  const active = props.active !== false;
  const [visited, setVisited] = useState(active);
  useEffect(() => { if (active) setVisited(true); }, [active]);
  useEffect(() => { setStarted(false); }, [prefs.homeAutoPlay]);
  const available = playbackSources(discoverySources);
  const hasSelection = prefs.homeMode === "all" ? available.length > 0 : available.some(p => prefs.homeIds.includes(p.meta.id));
  if (!active && !visited) return null;
  const paused = !prefs.homeAutoPlay && !started;
  const recent = library.filter((entry): entry is LibraryEntry & { lastProgress: LocalProgress } =>
    !!entry.lastProgress && (prefs.mature || !plugins.find(p=>p.meta.id===entry.pluginId)?.meta.mature))
    .sort((a,b)=>b.lastProgress.at-a.lastProgress.at).slice(0,3);
  const showRecent = pluginList.kind === "ready" && active && !app.watching && !app.fs && !app.clean && recent.length > 0;
  const choose = (event: { detail: number }) => setSelecting(event.detail > 0 ? "pointer" : "keyboard");
  return <div className={"cinema-home"+(showRecent?" has-history":"")}>
    <div className="cinema-home-stage">
      {paused ? <div className="cinema-home-empty">{pluginList.kind !== "ready" ? <PluginListFeedback state={pluginList} retry={reload} media/> : <>
        <h1>{hasSelection?"首页播放已暂停":available.length?"选择首页片源":"添加片源后开始观看"}</h1>
        {hasSelection && <GlassButton material="clear" size="md" optics={FREETV_MEDIA_OPTICS} className="cinema-home-play !text-white" aria-label="开始首页播放" title="开始首页播放" onClick={() => setStarted(true)}><IPlayF size={22}/></GlassButton>}
        <GlassButton material="clear" size="md" optics={FREETV_MEDIA_OPTICS} className="!text-white" onClick={available.length ? choose : props.manage}>{available.length ? "选择片源" : "添加片源"}</GlassButton>
      </>}</div> : <HomePlayback {...props} settings={choose}/>}
    </div>
    {showRecent && <section className="cinema-history" aria-label="继续观看"><h2>继续观看</h2><div className="cinema-history-list">{recent.map(entry=>{
      const source = sources.find(p=>p.meta.id===entry.pluginId);
      const {playlistId,episodeId} = entry.lastProgress;
      return <ResumeCard key={libraryKey(entry.pluginId,entry.mediaId)} entry={entry} available={!!source} artwork={!paused && !!source}
        onClick={()=>source ? app.push({kind:"media",pluginId:entry.pluginId,mediaId:entry.mediaId,start:{playlistId,episodeId,resume:true}}) : props.open(entry.pluginId,entry.mediaId)}/>;
    })}</div></section>}
    {active && <SourcePicker opening={selecting} plugins={available} close={()=>setSelecting(null)} manage={props.manage}/>}
  </div>;
}

function ResumeCard({ entry, available, artwork, onClick }: {entry: LibraryEntry & {lastProgress: LocalProgress}; available: boolean; artwork: boolean; onClick: () => void}) {
  const cover = entry.item.backdrop || entry.item.cover;
  const { urls: [url], pending } = usePreparedAssets(entry.pluginId, artwork && cover ? [cover] : []);
  const {positionSec,durationSec} = entry.lastProgress;
  return <button className="cinema-resume" onClick={onClick} aria-label={`${available?"继续观看":"来源不可用"} · ${entry.item.title}`}>
    <span className="cinema-thumb"><CoverImage src={url} pending={pending}/>{available && <span className="cinema-thumb-play"><IPlayF size={12}/></span>}</span>
    <span><strong>{entry.item.title}</strong><small>{!available?"来源不可用":durationSec && durationSec>positionSec ? `剩余 ${Math.ceil((durationSec-positionSec)/60)} 分钟` : `看到 ${fmtTime(positionSec)}`}</small>
    {!!durationSec && <progress aria-label="观看进度" max={durationSec} value={positionSec}/>}</span>
  </button>;
}

function HomePlayback({ open, manage, settings, active = true }: { open: OpenMedia; manage: () => void; settings: MouseEventHandler<HTMLElement>; active?: boolean }) {
  const host = useHost(), request = usePluginRequests(), app = useStore();
  const available = playbackSources(host.discoverySources);
  const chosen = host.prefs.homeMode === "all" ? available : host.prefs.homeIds.flatMap(id => available.find(p => p.meta.id === id) || []).slice(0, host.prefs.homeMode === "single" ? 1 : undefined);
  const signature = chosen.map(p => p.meta.id + p.revision).join("|");
  const [queue, setQueue] = useState<QueueItem[]>([]), [index, setIndex] = useState(0), [busy, setBusy] = useState(false);
  const [settledSignature, setSettledSignature] = useState<string | null>(null);
  const [snapshot, setSnapshot] = useState<QueueItem | null>(null);
  const [errors, setErrors] = useState<Record<string, string>>({}), [round, setRound] = useState(0);
  const pages = useRef(new Map<string, SourcePage>()), generation = useRef(0), loading = useRef(false), ids = useRef(new Set<string>());
  const [more, setMore] = useState(false);
  const load = async (advance = false) => {
    if (!active || loading.current) return;
    const remaining = chosen.filter(p => !pages.current.get(p.meta.id)?.done);
    if (!remaining.length) {
      setMore(false);
      return;
    }
    loading.current = true; setBusy(true);
    const epoch = generation.current;
    const cacheEpoch = metadataCacheGeneration();
    const baseQueueLength = queue.length;
    let appended = false;
    const unqueried = shuffle(remaining.filter(p => !pages.current.has(p.meta.id)));
    const queried = shuffle(remaining.filter(p => pages.current.has(p.meta.id)));
    const pool = [...unqueried, ...queried];

    const loadPlugin = async (plugin: InstalledPlugin) => {
      const id = plugin.meta.id;
      let state = pages.current.get(id);
      if (state?.done) return;
      const showSnapshot = (saved: HomePage) => {
        if (epoch !== generation.current || cacheEpoch !== metadataCacheGeneration()) return;
        const item = homeItems(saved)[0];
        if (item) setSnapshot(old => old ?? { plugin, item });
      };
      const clearSnapshot = () => setSnapshot(old => old?.plugin.meta.id === id ? null : old);
      try {
        if (!state) {
          const method = plugin.methods.includes("feed.list") ? "feed.list" : plugin.methods.includes("home.getSections") ? "home.getSections" : "catalog.list";
          const args: Record<string, unknown> = {};
          if (method === "catalog.list") {
            const saved = await contentSnapshot<Page<MediaItem>>(plugin, method, 'home').catch(() => null);
            if (epoch !== generation.current) return;
            if (saved) showSnapshot(saved);
            const categories = await request.read<Category[]>(plugin, "catalog.getCategories", {});
            if (epoch !== generation.current) return;
            const category = shuffle(categories)[0];
            args.categoryId = category?.children?.[0]?.id || category?.id;
            if (!args.categoryId) {
              pages.current.set(id, { method, args, done: true, seen: new Set() });
              clearSnapshot();
              return;
            }
          }
          state = { method, args, done: false, seen: new Set() };
        }
        if (epoch !== generation.current) return;
        const method = state.method;
        const homeCatalog = method === "catalog.list" && !state.cursor;
        const result = await request.read<HomePage>(plugin, method,
          { ...state.args, cursor: state.cursor, limit: 20 }, false,
          !state.cursor ? showSnapshot : undefined, homeCatalog ? 'home' : true);
        if (epoch !== generation.current) return;
        if (state.cursor) state.seen.add(state.cursor);
        state.done = !result.next || state.seen.has(result.next);
        state.cursor = result.next || undefined;
        pages.current.set(id, state);
        setErrors(old => { const next = { ...old }; delete next[id]; return next; });
        const items = homeItems(result);
        if (!items.length) clearSnapshot();
        const added = shuffle(items).filter(item => {
          const key = JSON.stringify([id, item.id]);
          if (ids.current.has(key)) return false;
          ids.current.add(key); return true;
        }).map(item => ({ plugin, item }));
        if (added.length) {
          setQueue(old => [...old, ...added]);
          if (advance && !appended) setIndex(baseQueueLength);
          appended = true;
        }
      } catch (e) {
        if (epoch === generation.current) setErrors(old => ({ ...old, [id]: `${plugin.meta.name}：${pluginError(e)}` }));
      }
    };

    while (pool.length > 0 && !appended && epoch === generation.current) {
      const wave = pool.splice(0, HOME_WAVE_SIZE);
      const worker = async () => {
        while (epoch === generation.current) {
          const plugin = wave.shift();
          if (!plugin) return;
          await loadPlugin(plugin);
        }
      };
      await Promise.all(Array.from({ length: Math.min(HOME_CONCURRENCY, wave.length) }, worker));
    }
    if (epoch !== generation.current) return;
    setMore(chosen.some(p => !pages.current.get(p.meta.id)?.done));
    setSettledSignature(signature);
    loading.current = false; setBusy(false);
  };
  useEffect(() => {
    generation.current++; request.cancelAll(); pages.current.clear(); ids.current.clear(); loading.current = false;
    setQueue([]); setSnapshot(null); setIndex(0); setErrors({}); setMore(false); void load();
    return () => { generation.current++; request.cancelAll(); };
  }, [signature, round]);
  useEffect(() => {
    if (active && !pages.current.size) void load();
  }, [active]);
  const next = () => { if (!active) return; if (index + 1 < queue.length) setIndex(index + 1); else if (more && !busy) void load(true); };
  const previous = () => { if (active) setIndex(Math.max(0, index - 1)); };
  const current = queue[index];
  const loadingContent = chosen.length > 0 && (busy || settledSignature !== signature);
  const snapshotCover = !current && (snapshot?.item.backdrop || snapshot?.item.cover);
  const snapshotPoster = usePreparedAssets(snapshot?.plugin.meta.id || "", snapshotCover ? [snapshotCover] : []);
  const before = queue[index - 1], after = queue[index + 1];
  const beforePoster = usePreparedAssets(before?.plugin.meta.id || '', before?.item.cover ? [before.item.cover] : []);
  const afterPoster = usePreparedAssets(after?.plugin.meta.id || '', after?.item.cover ? [after.item.cover] : []);
  useEffect(() => {
    if (active && more && queue.length - index < 4 && !loading.current) void load();
  }, [active, index, queue.length, more]);
  useEffect(() => {
    if (!active || !after || after.item.entryEpisodeId) return;
    const timer = window.setTimeout(() => { void readMetadata(after.plugin, 'media.getDetail', { id: after.item.id }, false, false).catch(() => {}); }, 600);
    return () => clearTimeout(timer);
  }, [active, after?.plugin.meta.id, after?.plugin.revision, after?.item.id]);
  return <div className="legacy-home">
    {current ? <PluginMediaDetail key={JSON.stringify([current.plugin.meta.id,current.plugin.revision,current.item.id])} active={active} plugin={current.plugin} mediaId={current.item.id} entryEpisodeId={current.item.entryEpisodeId} entryItem={current.item} manage={manage} onSwitch={(pluginId,mediaId,start)=>app.push({kind:"media",pluginId,mediaId,start})} presentation={{mode:"preview",onChooseSource:settings,title:current.item.title,queueIndex:index,total:queue.length,onNext:index+1<queue.length||more?next:undefined,onPrevious:index?previous:undefined,nextPreview:after?{title:after.item.title,poster:afterPoster.urls[0],posterPending:afterPoster.pending}:undefined,previousPreview:before?{title:before.item.title,poster:beforePoster.urls[0],posterPending:beforePoster.pending}:undefined}}/>
      : <div className="cinema-home-empty">
        {snapshot && <CoverImage src={snapshotPoster.urls[0]} pending={snapshotPoster.pending} className="cinema-snapshot-cover w-auto max-w-1/2 max-h-[42vh] rounded-lg object-contain"/>}
        {snapshot && <h1>{snapshot.item.title}</h1>}
        {host.pluginList.kind !== "ready" ? <PluginListFeedback state={host.pluginList} retry={host.reload} media/>
          : loadingContent ? <LoadingStatus media>正在加载首页内容…</LoadingStatus> : <>
            {!snapshot && <h1>{available.length ? "暂无可播放内容" : "添加片源后开始观看"}</h1>}
            <GlassButton material="clear" size="md" optics={FREETV_MEDIA_OPTICS} className="!text-white" onClick={available.length ? settings : manage}>{available.length ? "选择片源" : "添加片源"}</GlassButton>
          </>}
      </div>}
    {!!Object.keys(errors).length&&<details className="hpp-home-errors"><summary>{Object.keys(errors).length} 个片源暂不可用</summary>{Object.values(errors).map(e=><Notice key={e} error={e}/>)}<Button size="sm" onClick={()=>void load()}>重试</Button></details>}
  </div>;
}

export function SourcePicker({ opening, plugins, close, manage }: { opening: SourcePickerOpening; plugins: InstalledPlugin[]; close: () => void; manage: () => void }) {
  const { theme } = useGlassPreferences();
  const { prefs, setPrefs, pluginList, reload } = useHost(), ref = useRef<HTMLDialogElement>(null);
  const onClose = useRef(close);
  onClose.current = close;
  const [mode, setMode] = useState(prefs.homeMode), [ids, setIds] = useState(prefs.homeIds);
  useLayoutEffect(() => {
    if (!opening) return;
    setMode(prefs.homeMode);
    setIds(prefs.homeIds);
    const dialog = ref.current!;
    dialog.toggleAttribute("data-motion", opening === "pointer");
    dialog.showModal();
    const unregister = registerBackHandler(() => {
      dialog.removeAttribute("data-motion");
      onClose.current();
      return true;
    });
    return () => { unregister(); dialog.close(); };
  }, [opening]);
  function dismiss(animate = false) {
    ref.current!.toggleAttribute("data-motion", animate);
    close();
  }
  return <dialog ref={ref} className="hpp-source-picker" aria-labelledby="source-picker-title"
    onCancel={event => { event.preventDefault(); dismiss(); }}
    onClick={event => { if (event.target === event.currentTarget) dismiss(event.detail > 0); }}>
    <GlassCard as="div" blur={12} tint={theme === "dark" ? 0.8 : 0.9} optics={FREETV_DIALOG_OPTICS} className="hpp-picker-frame hg-dialog-glass-frame">
      <div className="hg-dialog-scroll hpp-picker-scroll">
        <div className="hpp-picker-heading">
          <div><h2 id="source-picker-title">选择首页片源</h2><p>从选中的片源随机播放，选择会自动记住</p></div>
          <IconButton aria-label="关闭片源选择" onClick={event => dismiss(event.detail > 0)}><IClose size={20}/></IconButton>
        </div>
        <SegmentedControl className="hpp-picker-modes" label="片源选择模式" value={mode}
          options={[{ value: "single", label: "单选" }, { value: "multiple", label: "多选" }, { value: "all", label: "全选" }]}
          onChange={nextMode => {
            setMode(nextMode);
            if (nextMode === "single") setIds(ids.filter(id => plugins.some(plugin => plugin.meta.id === id)).slice(0, 1));
          }}/>
        <div className="hpp-picker-list">{plugins.map(p => <label key={p.meta.id}><span className="hpp-plugin-icon"><IGrid size={20}/></span><span><strong>{p.meta.name}</strong><small>{p.meta.description || "已启用的数据源"}</small></span><input name="home-source" type={mode === "single" ? "radio" : "checkbox"} disabled={mode === "all"} checked={mode === "all" || ids.includes(p.meta.id)} onChange={e => setIds(mode === "single" ? [p.meta.id] : e.target.checked ? [...ids, p.meta.id] : ids.filter(id => id !== p.meta.id))}/></label>)}</div>
        {!plugins.length && (pluginList.kind !== "ready" ? <PluginListFeedback state={pluginList} retry={reload}/>
          : <p className="hpp-muted">还没有可播放的片源。</p>)}
        <footer>
          <Button onClick={() => { dismiss(); manage(); }}>管理插件</Button>
          <Button onClick={() => { setMode("multiple"); setIds([]); }}>清空</Button>
          <Button variant="primary" onClick={event => { setPrefs({ homeMode: mode, homeIds: ids }); dismiss(event.detail > 0); }}>保存</Button>
        </footer>
      </div>
    </GlassCard>
  </dialog>;
}
