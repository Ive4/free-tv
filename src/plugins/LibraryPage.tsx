import { useCallback, useEffect, useRef, useState } from "react";
import { Notice, type OpenMedia } from "./BrowsePages";
import { useHost, libraryKey, type LibraryEntry } from "./HostContext";
import { pluginCommand, pluginError } from "./client";
import { usePluginRequests } from "./usePluginRequests";
import { usePreparedAssets } from "./MediaCards";
import CoverImage from "../components/CoverImage";
import { syncTracking } from "./tracking";
import { useAutoLibrarySync } from "./LibrarySync";
import type { MediaDetail } from "./protocol";
import { Button, GlassNativeSelect, SegmentedControl } from "../components/ui";
import { Checkbox } from "../components/liquid-glass/controls/Checkbox";
import { GlassInput } from "../components/liquid-glass/glass-input";
import { PhoneRemotePanel } from "../remote/PhoneRemote";
import { useStore } from "../store";
import { isMobile } from "../environment";
import { ICheck, IDownload, IHist, IMore, IPhone, IRefresh, ISearch, ISparkF, IStar, ITelevision, ITrash } from "../icons";
import { FREETV_INPUT_OPTICS, useGlassPreferences } from "../components/liquidGlassSupport";
import "./library-page.css";

type FavoriteSort = "updates" | "watched" | "title";

function trackingRank(entry: LibraryEntry) {
  return entry.tracking ? (entry.trackingUpdate ? 2 : 1) : 0;
}

export default function LibraryPage({ open, openTvRemote, tvRemoteEnabled, active }: {
  open: OpenMedia;
  openTvRemote: () => void;
  tvRemoteEnabled: boolean;
  active: boolean;
}) {
  const app = useStore();
  const { theme } = useGlassPreferences();
  const host = useHost(), request = usePluginRequests(), [kind, setKind] = useState<"favorite" | "history" | "tv">("favorite");
  useAutoLibrarySync(active);
  const openSmart = () => app.push({ kind: "remoteSmart" });
  const [favoriteSort, setFavoriteSort] = useState<FavoriteSort>("updates");
  const [filter,setFilter]=useState("");
  const [selecting, setSelecting] = useState(false), [selected, setSelected] = useState<string[]>([]);
  const [error, setError] = useState(""), [busy, setBusy] = useState(false), [notice, setNotice] = useState("");
  const scroll = useRef<HTMLDivElement>(null);
  const pullHint = useRef<HTMLDivElement>(null);
  const checking = useRef(false);
  const canPullRefresh = isMobile && !app.isTv && kind === "favorite";
  const { library, sources, refreshLibrary } = host;
  const visible = library.filter(e => kind === "history" ? !!e.lastProgress : e.favorite || e.tracking)
    .filter(e => host.prefs.mature || !host.plugins.find(p => p.meta.id === e.pluginId)?.meta.mature)
    .filter(e=>e.item.title.toLocaleLowerCase().includes(filter.trim().toLocaleLowerCase()))
    .sort((a, b) => {
      if (kind === "history") return (b.lastProgress?.at ?? 0) - (a.lastProgress?.at ?? 0);
      if (favoriteSort === "watched") return (b.lastProgress?.at ?? 0) - (a.lastProgress?.at ?? 0) || b.updatedAt - a.updatedAt;
      if (favoriteSort === "title") return a.item.title.localeCompare(b.item.title, "zh-CN");
      return trackingRank(b) - trackingRank(a)
        || (b.trackingUpdate?.at ?? b.item.updatedAt ?? b.updatedAt) - (a.trackingUpdate?.at ?? a.item.updatedAt ?? a.updatedAt);
    });
  useEffect(() => { setSelecting(false); setSelected([]); }, [kind]);
  useEffect(() => {
    scroll.current?.querySelectorAll("details.library-card-menu[open]").forEach(el => el.removeAttribute("open"));
  }, [kind, selecting]);
  const selectedEntries = visible.filter(entry => selected.includes(libraryKey(entry.pluginId, entry.mediaId)));
  const removeHistory = async (all: boolean) => {
    if (!window.confirm(all ? "清空本机观看历史？收藏不会被删除。" : `删除选中的 ${selectedEntries.length} 条观看历史？收藏不会被删除。`)) return;
    setBusy(true); setError("");
    try {
      if (all) await pluginCommand("library.history.clear");
      else await pluginCommand("library.history.remove", { items: selectedEntries.map(({pluginId,mediaId}) => ({pluginId,mediaId})) });
      await host.refreshLibrary(); setSelected([]); setSelecting(false);
    } catch (e) { setError(pluginError(e)); } finally { setBusy(false); }
  };
  const checkUpdates = useCallback(async () => {
    if (checking.current) return;
    checking.current = true;
    setBusy(true); setError(""); setNotice(""); let count = 0;
    try {
      for (const source of sources.filter(p => p.methods.includes("media.getDetail"))) {
        const entries = library.filter(e => e.pluginId === source.meta.id && e.tracking);
        for (let i = 0; i < entries.length; i += 50) {
          const batch = entries.slice(i, i + 50);
          const reportedUpdates = new Map<string, number>();
          if (source.methods.includes("updates.check")) {
            try {
              const results = await request<{ mediaId: string; updatedAt?: number }[]>("call", {
                id: source.meta.id, method: "updates.check", args: { items: batch.map(e => ({ mediaId: e.mediaId, episodeCount: e.item.episodeCount, updatedAt: e.item.updatedAt })) },
              });
              for (const result of results) {
                if (result.updatedAt !== undefined) reportedUpdates.set(result.mediaId, result.updatedAt);
              }
            } catch (cause) { setError(`${source.meta.name}：${pluginError(cause)}`); }
          }
          for (const entry of batch) {
            try {
              const detail = await request<MediaDetail>("call", { id: source.meta.id, method: "media.getDetail", args: { id: entry.mediaId } });
              if (detail.id !== entry.mediaId) throw new Error("片源返回了不同作品的详情");
              const added = await syncTracking(request, {
                pluginId: source.meta.id, detail, preferredId: entry.trackingPlaylistId ?? entry.lastProgress?.playlistId,
                updatedAt: reportedUpdates.get(entry.mediaId),
              });
              if (added > 0) count++;
            } catch (cause) {
              setError(`${source.meta.name}：${pluginError(cause)}`);
            }
          }
        }
      }
      await refreshLibrary(); setNotice(`已检查追更，${count} 部作品有变化`);
    } catch (cause) {
      setError(pluginError(cause));
    } finally { checking.current = false; setBusy(false); }
  }, [library, sources, refreshLibrary, request]);
  useEffect(() => {
    const scroller = scroll.current, hint = pullHint.current;
    if (!canPullRefresh || busy || !scroller || !hint) return;
    const threshold = 72;
    let start: { x: number; y: number } | null = null;
    let distance = 0;
    const reset = () => {
      start = null;
      distance = 0;
      hint.hidden = true;
    };
    const onStart = (event: TouchEvent) => {
      reset();
      if (scroller.scrollTop > 0 || event.touches.length !== 1 ||
        (event.target instanceof Element && event.target.closest("input, select, textarea, .library-search-actions"))) return;
      const { clientX: x, clientY: y } = event.touches[0];
      start = { x, y };
    };
    const onMove = (event: TouchEvent) => {
      if (!start) return;
      if (event.touches.length !== 1 || scroller.scrollTop > 0) return reset();
      const { clientX, clientY } = event.touches[0];
      const dy = clientY - start.y;
      if (dy < -8 || Math.abs(clientX - start.x) > Math.max(8, dy)) return reset();
      distance = Math.max(0, dy);
      if (distance < 8) { hint.hidden = true; return; }
      if (event.cancelable) event.preventDefault();
      hint.hidden = false;
      hint.textContent = distance >= threshold ? "松开刷新" : "下拉刷新";
      hint.style.transform = `translateY(${Math.min(distance / 2, 44) - 32}px)`;
    };
    const onEnd = () => {
      const ready = distance >= threshold;
      reset();
      if (ready) void checkUpdates();
    };
    scroller.addEventListener("touchstart", onStart, { passive: true });
    scroller.addEventListener("touchmove", onMove, { passive: false });
    scroller.addEventListener("touchend", onEnd);
    scroller.addEventListener("touchcancel", reset);
    return () => {
      reset();
      scroller.removeEventListener("touchstart", onStart);
      scroller.removeEventListener("touchmove", onMove);
      scroller.removeEventListener("touchend", onEnd);
      scroller.removeEventListener("touchcancel", reset);
    };
  }, [canPullRefresh, busy, checkUpdates]);
  const compact = isMobile && !app.isTv;
  const inlineTabs = !compact;
  const libraryTabs = [
    ...([["favorite", "收藏", IStar], ["history", "历史", IHist]] as const).map(([id, label, Icon]) => ({
      value: id,
      label: <><Icon size={15}/><span>{label}{!compact ? ` (${library.filter(entry => id === "history" ? entry.lastProgress : entry.favorite || entry.tracking).length})` : ""}</span></>,
    })),
    {
      value: "downloads" as const,
      label: <><IDownload size={15}/><span>离线下载</span></>,
      onSelect: () => app.push({ kind: "downloads" }),
    },
    ...(compact ? [{ value: "tv" as const, label: <><ITelevision size={15}/><span>电视</span></> }] : []),
  ];
  const tabs = <SegmentedControl as="nav" className="hpp-library-tabs" label="片库分栏" value={kind}
    options={libraryTabs}
    onChange={value => { if (value !== "downloads") setKind(value); }}/>;
  const hasHeaderTools = kind === "tv" || app.isTv || app.desktopTvMode;
  return <div className={"hpp-page hpp-library-page refined-page discovery-page"+(compact?" refined-mobile":"")}>{hasHeaderTools && <header className="hpp-header library-header">
    <div className="hpp-header-tools">
      {kind === "tv" && <Button className="library-device-button" onClick={openSmart}><ISparkF size={16}/>智能服务</Button>}
      {(app.isTv || app.desktopTvMode) && <Button className="library-device-button" data-tv-local aria-haspopup="dialog" onClick={openTvRemote}>
        <IPhone size={16}/>手机遥控 <span className="text-mut">{tvRemoteEnabled ? "已开启" : "已关闭"}</span>
      </Button>}
    </div>
  </header>}
  {!inlineTabs && tabs}
  <div className="hpp-scroll" key={kind === "tv" ? "tv" : "library"} ref={scroll}>
    {canPullRefresh && <div className="library-pull-feedback" aria-hidden="true"><div className="library-pull-hint" ref={pullHint} hidden/></div>}
    <div className="hpp-content">
    {kind === "tv" ? <PhoneRemotePanel active={active} openSmart={openSmart}/> : <>
    <div className="library-workspace">
      {inlineTabs && tabs}
      <div className="library-control-bar">
        <GlassInput
          size={compact ? "lg" : "md"}
          data-theme={theme}
          className="library-filter-input max-w-full"
          start={<ISearch size={16}/>}
          aria-label="筛选片库作品"
          placeholder="筛选作品…"
          clearLabel="清空输入"
          value={filter}
          onValueChange={setFilter}
          blur={6}
          tint={theme === "dark" ? 0.62 : 0.82}
          optics={FREETV_INPUT_OPTICS}
        />
        {kind === "favorite" && <div className="library-search-actions">
          <GlassNativeSelect wrapperClassName="library-sort-wrap" className="library-sort" aria-label="收藏排序" value={favoriteSort} onChange={event => {
            const value = event.currentTarget.value;
            if (value === "updates" || value === "watched" || value === "title") setFavoriteSort(value);
          }}>
            <option value="updates">更新优先</option>
            <option value="watched">最近观看</option>
            <option value="title">按片名</option>
          </GlassNativeSelect>
          <Button className="library-refresh" aria-label="检查追更" title={busy ? "检查中…" : "检查追更"}
            aria-busy={busy || undefined} disabled={busy} onClick={() => void checkUpdates()}>
            <IRefresh size={16}/>
          </Button>
        </div>}
        {kind === "history" && <div className="hpp-library-toolbar">
          {selecting ? <>
            <Button disabled={busy} onClick={() => setSelected(visible.slice(0, 500).map(e => libraryKey(e.pluginId, e.mediaId)))}>
              {visible.length > 500 ? "选择前 500 条" : "全选当前列表"}
            </Button>
            <Button className="library-delete-selected" disabled={busy || !selectedEntries.length} onClick={() => void removeHistory(false)}>
              <ITrash size={16}/>删除所选 ({selectedEntries.length})
            </Button>
            <Button disabled={busy} onClick={() => { setSelecting(false); setSelected([]); }}>取消选择</Button>
          </> : <>
            <Button disabled={busy || !visible.length} onClick={() => setSelecting(true)}><ICheck size={16}/>选择历史</Button>
            <Button disabled={busy || !visible.length} onClick={() => void removeHistory(true)}><ITrash size={16}/>清空观看历史</Button>
          </>}
        </div>}
      </div>
    </div>
    <Notice error={error || host.error}/>
    {kind === "favorite" && notice && <p className="library-notice" role="status">{notice}</p>}
      {!!visible.length && <>
        <div className="library-list-heading">
          <h2>{kind === "history" ? "观看历史" : "收藏与追更"}</h2>
          <span className="library-count">{visible.length} {kind === "history" ? "条记录" : "部作品"}</span>
        </div>
        <section className={"hpp-local-library" + (kind === "history" ? " library-history" : "")}>
          {visible.map(entry => {
            const key = libraryKey(entry.pluginId, entry.mediaId);
            const checked = selected.includes(key);
            return <LibraryCard key={key} entry={entry} open={open} history={kind === "history"} fail={setError}
              selection={kind === "history" && selecting ? {
                checked,
                disabled: busy || selected.length >= 500 && !checked,
                change: value => setSelected(old => value ? [...old, key] : old.filter(id => id !== key)),
              } : undefined}/>;
          })}
        </section>
      </>}
      {!visible.length&&<div className="hpp-empty"><div className="library-empty-icon">{kind==="history"?<IHist size={28}/>:<IStar size={28}/>}</div><h2>{filter.trim()?"没有匹配的作品":kind==="history"?"暂无观看历史":"暂无收藏或追更"}</h2>
        {filter.trim() ? <Button size="sm" onClick={()=>setFilter("")}>清除筛选</Button> : <p>{kind==="history"?"播放过的作品与观看进度会自动保存。":"在播放器或作品详情中收藏，无需登录。"}</p>}
      </div>}
    </>}
  </div></div></div>;
}
function LibraryCard({entry,open,history,fail,selection}:{entry:LibraryEntry;open:OpenMedia;history:boolean;fail:(error:string)=>void;selection?:{checked:boolean;disabled:boolean;change:(checked:boolean)=>void}}) {
  const { theme } = useGlassPreferences();
  const host=useHost(),plugin=host.sources.find(p=>p.meta.id===entry.pluginId),installed=host.plugins.find(p=>p.meta.id===entry.pluginId);
  const { urls, pending } = usePreparedAssets(entry.pluginId, plugin && entry.item.cover ? [entry.item.cover] : []);
  const progress = entry.lastProgress;
  const update = plugin && entry.trackingUpdate ? `更新至${entry.trackingUpdate.label}` : undefined;
  return <article className={"hpp-local-entry" + (selection?.checked ? " is-selected" : "")}>
    {selection && <div className="history-selection"><Checkbox size="sm" theme={theme} ariaLabel={"选择历史 · "+entry.item.title} label="选择" checked={selection.checked} disabled={selection.disabled} onChange={selection.change}/></div>}
    <button type="button" className="hpp-library-cover" aria-label={history ? "继续观看" : "查看作品"} disabled={!plugin?.methods.includes("media.getDetail")} onClick={()=>open(entry.pluginId,entry.mediaId,entry.item)}>
      <div className="hpp-poster">
        <CoverImage src={urls[0]} pending={pending} loading="lazy"/>
        <small className={update ? "library-update-badge" : undefined} title={update}>{!plugin ? "来源不可用" : update || (history ? "继续观看" : entry.tracking ? "追更中" : "已收藏")}</small>
        {progress?.durationSec ? <>
          <div className="library-poster-progress" aria-hidden="true">
            <span style={{ width: `${Math.min(100, Math.max(2, (progress.positionSec / progress.durationSec) * 100))}%` }}/>
          </div>
          <progress className="sr-only" max={progress.durationSec} value={progress.positionSec}/>
        </> : null}
      </div>
    </button>
    <div className="library-card-info">
      <div className="library-card-copy">
        <h3>{entry.item.title}</h3>
        <p className="hpp-muted">{installed?.meta.name||"来源已移除"}{history&&progress?` · 看到 ${Math.floor(progress.positionSec/60)}:${String(Math.floor(progress.positionSec%60)).padStart(2,"0")}`:""}</p>
      </div>
      <details className="library-card-menu">
        <summary aria-label={"管理作品 · "+entry.item.title}><IMore size={16}/></summary>
        <div className="library-card-menu-panel">
          {entry.favorite && <button type="button" className="library-menu-item is-danger" onClick={()=>void host.put(entry.pluginId,entry.item,{favorite:false}).catch(e=>fail(pluginError(e)))}>取消本地收藏</button>}
          <AssociatedSources entry={entry} open={open}/>
        </div>
      </details>
    </div>
  </article>;
}
function AssociatedSources({ entry, open }: { entry: LibraryEntry; open: OpenMedia }) {
  const host = useHost(), request = usePluginRequests(), [expanded, setExpanded] = useState(false);
  const [sources, setSources] = useState<LibraryEntry[]>([]), [error, setError] = useState("");
  useEffect(() => {
    if (!expanded) return;
    let live = true;
    void request<LibraryEntry[]>("library.sources.get", { pluginId: entry.pluginId, mediaId: entry.mediaId }).then(result => { if (live) setSources(result); }).catch(e => { if (live) setError(pluginError(e)); });
    return () => { live = false; request.cancelAll(); };
  }, [expanded, entry.pluginId, entry.mediaId, request]);
  return <div className="library-associated-sources"><button type="button" className="library-menu-item" aria-expanded={expanded} onClick={() => setExpanded(v => !v)}>关联来源</button>{expanded && <div className="library-associated-list"><Notice error={error}/>{sources.filter(e => host.prefs.mature || !host.plugins.find(p => p.meta.id === e.pluginId)?.meta.mature).map(source => {
    const plugin = host.sources.find(p => p.meta.id === source.pluginId);
    return <button type="button" className="library-menu-item" key={libraryKey(source.pluginId, source.mediaId)} disabled={!plugin?.methods.includes("media.getDetail")} onClick={() => open(source.pluginId, source.mediaId, source.item)}>{source.item.title} · {plugin?.meta.name || source.pluginId}{plugin ? (source.trackingUpdate ? ` · 更新至${source.trackingUpdate.label}` : "") : " · 来源不可用"}</button>;
  })}{!sources.length && !error && <p className="hpp-muted">尚未关联其他来源</p>}</div>}</div>;
}
