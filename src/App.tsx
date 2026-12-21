import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useStore, type Tab } from "./store";
import { isMobile } from "./environment";
import { isSelectPickerOpen, useTvNavigation } from "./tvNavigation";
import { MainNavigation, DesktopTitleBar } from "./components/DesktopChrome";
import ResizeHandles from "./components/ResizeHandles";
import Plugins from "./pages/Plugins";
import { HostProvider, useHost } from "./plugins/HostContext";
import PluginImportToast from "./plugins/PluginImportToast";
import PluginUpdateToast from "./plugins/PluginUpdateToast";
import { BrowseFrame, PluginCategory, PluginSearch } from "./plugins/BrowsePages";
import PluginMediaDetail from "./plugins/PluginMediaDetail";
import LibraryPage from "./plugins/LibraryPage";
import ApplicationSettings from "./plugins/ApplicationSettings";
import OpenMedia from "./plugins/OpenMedia";
import DownloadsPage from "./plugins/DownloadsPage";
import CacheSettings from "./plugins/CacheSettings";
import LivePage from "./plugins/LivePage";
import ArticlePage, { ArticleList } from "./plugins/ArticlePage";
import FeedPage from "./plugins/FeedPage";
import type { MediaItem } from "./plugins/protocol";
import type { SourceStart } from "./plugins/sourceMatching";
import { normalizedTitle } from "./plugins/searchModel";
import { pendingUpdates } from "./plugins/updateClient";
import "./plugins/plugins.css";
import "./plugins/shell.css";
import "./plugins/legacy-adapter.css";
import "./plugins/watch-experience.css";
import "./plugins/refined-pages.css";
import "./components/glass-navigation.css";
import "./components/interaction-motion.css";
import "./styles/android-tv.css";
import ImmersiveHome from "./plugins/ImmersiveHome";
import { runBack } from "./back";
import { animateEntrance, dialogTransform, MOTION_PRESETS, pointerMotion } from "./motion";
import { addPluginListener, invoke } from "@tauri-apps/api/core";
import { TvPairingPrompt, TvRemotePanel, useTvRemote } from "./remote/TvRemote";
import { SmartRemoteSettings } from "./remote/PhoneRemote";
import { usePlaybackHandoffReceiver } from "./remote/PlaybackHandoffReceiver";
import { sameHandoff, type HandoffStart } from "./remote/playbackHandoff";
import { blurRemoteField, focusRemoteField, readTvViewing, remoteFill, remotePlayback } from "./remote/tvActions";
import { GlassStyles } from "./components/liquid-glass/glass-layer";
import { Button } from "./components/ui";
import { useSyncGlassGlobals } from "./components/liquidGlassSupport";
const tabOrder: readonly Tab[] = ["home", "search", "category", "profile"];
export default function App() { return <HostProvider><GlassStyles/><Application/></HostProvider>; }
function Application() {
  useSyncGlassGlobals();
  const app=useStore(),host=useHost(),top=app.stack[app.stack.length-1];
  const { isTv } = app;
  const remoteAvailable = isTv || app.desktopTvMode;
  const nativeDock = app.platform === "harmony" || app.platform === "android" && !isTv;
  const canvasPage = top?.kind === "media" ? app.stack[app.stack.length - 2] : top;
  const sharedCanvas = !!canvasPage || app.tab !== "home";
  const smartSettingsOpen = top?.kind === "remoteSmart";
  const showMobileNav = isMobile && !isTv && (!top || top.kind === "settings") && !app.fs && !app.clean && !app.watching;
  const motion = MOTION_PRESETS[app.motionLevel];
  const root = useRef<HTMLDivElement>(null);
  const remoteFocus = useTvNavigation(root, remoteAvailable, isTv);
  const [remoteOpen, setRemoteOpen] = useState(false);
  const [visitedTabs, setVisitedTabs] = useState<Partial<Record<Tab, boolean>>>(() =>
    app.tab === "home" ? {} : { [app.tab]: true },
  );
  useEffect(() => {
    if (app.tab !== "home") {
      setVisitedTabs(prev => (prev[app.tab] ? prev : { ...prev, [app.tab]: true }));
    }
  }, [app.tab]);
  const handoff = usePlaybackHandoffReceiver({
    readViewing: readTvViewing,
    open: start => app.push({ kind: "media", pluginId: start.target.pluginId, mediaId: start.target.mediaId, start }),
    close: key => {
      if (top?.kind === "media" && top.start && "kind" in top.start && sameHandoff(top.start.key, key)) app.pop();
    },
    blocked: remoteOpen,
  });
  const remote = useTvRemote(remoteAvailable, async action => {
    if (remoteOpen) return "请先在电视上关闭手机遥控面板。";
    if (root.current!.dataset.input !== "keyboard") root.current!.dataset.input = "keyboard";
    switch (action.kind) {
      case "move": return remoteFocus.current(action.direction);
      case "confirm": return remoteFocus.current("confirm");
      case "back":
        backRef.current(false);
        return "已向电视发送返回。";
      case "fill": return remoteFill(action.field, action.value);
      case "prepareImport":
      case "reviewPlugins": {
        if (document.querySelector("[data-tv-modal][data-tv-local]")) return "请在电视上完成当前操作后再发送。";
        if (app.watching) await remotePlayback({ kind: "pause" });
        if (action.kind === "prepareImport") {
          app.push({ kind: "plugins", remoteImport: { kind: "locations", locations: action.locations } });
          return "地址已发送，请在电视上点击「读取」。";
        }
        app.push({ kind: "plugins", remoteImport: { kind: "preview", preview: action.preview } });
        return "插件已发送，请在电视上确认导入。";
      }
      case "search": {
        const sources = host.discoverySources.filter(source => source.methods.includes("search.search"));
        if (!sources.some(source => host.prefs.searchMode === "all" || host.prefs.searchIds.includes(source.meta.id))) {
          return "当前没有已启用的搜索片源。";
        }
        if (app.watching) await remotePlayback({ kind: "pause" });
        const page = { kind: "remoteSearch", query: action.query } as const;
        if (top?.kind === "remoteSearch") app.replace(page);
        else app.push(page);
        return "电视已接受搜索。";
      }
      case "resumeHistory": {
        if (document.querySelector("[data-tv-modal][data-tv-local]")) return "请在电视上完成当前操作后再发送。";
        const title = action.title === undefined ? undefined : normalizedTitle(action.title);
        const history = host.library.flatMap(entry => {
          const progress = entry.lastProgress;
          const source = host.sources.find(source => source.meta.id === entry.pluginId);
          return progress && source && (host.prefs.mature || !source.meta.mature) &&
            (title === undefined || normalizedTitle(entry.item.title) === title) ? [{ entry, progress }] : [];
        }).sort((a, b) => b.progress.at - a.progress.at);
        if (title !== undefined && history.length > 1) return "找到多个同名观看记录，请在电视历史中选择来源。";
        const match = history[0];
        if (!match) return "没有找到可续播的本地观看记录。";
        const { entry, progress: { playlistId, episodeId } } = match;
        const page = { kind: "media", pluginId: entry.pluginId, mediaId: entry.mediaId, start: { playlistId, episodeId, resume: true } } as const;
        if (top?.kind === "media") {
          await remotePlayback({ kind: "pause" });
          app.replace(page);
        } else app.push(page);
        return `电视正在续播「${entry.item.title}」。`;
      }
      default: return remotePlayback(action);
    }
  }, isTv && app.platform === "android" && host.pluginList.kind === "ready" ? handoff : undefined);
  const [changingTvMode, setChangingTvMode] = useState(false);
  async function setDesktopTvMode(on: boolean) {
    setChangingTvMode(true);
    try {
      if (!on) {
        await remote.stopService();
        setRemoteOpen(false);
      }
      app.setDesktopTvMode(on);
    } finally { setChangingTvMode(false); }
  }
  const trigger = useRef<HTMLButtonElement | null>(null);
  const openers = useRef<(HTMLButtonElement | null)[]>([]);
  const previousRoute = useRef({ tab: app.tab, top, depth: app.stack.length });
  useLayoutEffect(() => {
    const previous = previousRoute.current;
    const depth = app.stack.length;
    previousRoute.current = { tab: app.tab, top, depth };
    if ((previous.top?.key ?? previous.tab) === (top?.key ?? app.tab)) return;
    if (depth === 0 && previous.depth === 0) {
      openers.current = [];
    } else if (depth > previous.depth) {
      openers.current.push(trigger.current);
      trigger.current = null;
    } else if (depth < previous.depth) {
      const opener = openers.current.splice(depth)[0];
      const activeEl = document.activeElement;
      const lostFocus = !activeEl || activeEl === document.body || !!activeEl.closest("[inert]");
      if ((previous.top?.kind === "media" || lostFocus) && opener?.isConnected && !opener.closest("[inert]")) {
        opener.focus({ preventScroll: true });
        return;
      }
    }
    if (top?.kind === "media") return;
    const surface = root.current!.querySelector<HTMLElement>("[data-route-surface]");
    if (!surface) return;
    if (isTv && depth > previous.depth && top && !document.activeElement?.closest(".hg-titlebar")) {
      const firstControl = [...surface.querySelectorAll<HTMLElement>("button:not(:disabled), a[href], summary, [tabindex='0']")]
        .find(el => !el.closest("[hidden], [inert], [aria-hidden=true]") && el.getClientRects().length > 0 && getComputedStyle(el).visibility === "visible");
      firstControl?.focus({ preventScroll: true });
    }
    const preset = pointerMotion(surface);
    if (!preset) return;
    const stacked = !!(previous.top || top);
    const direction = stacked ? (depth < previous.depth ? -1 : 1)
      : (tabOrder.indexOf(app.tab) < tabOrder.indexOf(previous.tab) ? -1 : 1);
    const animation = animateEntrance(surface, { preset, effect: "page", direction });
    return () => animation.cancel();
  }, [app.motionLevel, app.tab, app.stack, top]);
  const backRef=useRef((_allowExit = true)=>{});
  backRef.current=(allowExit = true)=>{if(runBack(10))return;if(app.fs){app.setFs(false);return;}if(document.fullscreenElement){void document.exitFullscreen();return;}if(runBack())return;if(app.stack.length)app.pop();else if(app.tab!=="home")app.setTab("home");else if(allowExit)void invoke("plugin:app|exit",{code:0}).catch(()=>{});};
  useEffect(()=>{if(app.platform!=="android" && app.platform!=="harmony")return;let disposed=false;let listener:{unregister:()=>Promise<void>}|undefined;void addPluginListener("app","back-button",()=>backRef.current()).then(l=>{if(disposed)void l.unregister();else listener=l;}).catch(()=>{});return()=>{disposed=true;void listener?.unregister();};},[app.platform]);
  useEffect(() => {
    if (app.platform !== "android" || isTv) return;
    let generation = 0;
    const refresh = () => {
      if (document.visibilityState !== "visible") return;
      const requested = ++generation;
      void invoke<{ bottom: number | null }>("android_dock_inset").then(({ bottom }) => {
        if (requested === generation && bottom !== null) document.documentElement.style.setProperty("--mobile-dock-inset", `${bottom}px`);
      }).catch(() => {});
    };
    refresh();
    window.addEventListener("resize", refresh);
    document.addEventListener("visibilitychange", refresh);
    return () => {
      generation++;
      window.removeEventListener("resize", refresh);
      document.removeEventListener("visibilitychange", refresh);
    };
  }, [app.platform, isTv]);
  const manage=(focusId?:string)=>{host.clearAuth();app.push({kind:"plugins",focusId});};
  const open=(pluginId:string,mediaId:string,item?:MediaItem)=>app.push({kind:"media",pluginId,mediaId,item});
  useEffect(()=>{const fn=(e:KeyboardEvent)=>{
    root.current!.dataset.input = "keyboard";
    if(isSelectPickerOpen(e.target))return;
    if(isTv && e.key==="Escape" && !e.defaultPrevented){e.preventDefault();backRef.current(isMobile);return;}
    const target = e.target instanceof Element ? e.target : null;
    if(e.defaultPrevented||document.querySelector("dialog[open]")||target?.closest("[role=dialog]"))return;
    if(e.key==="Escape"){
      if(target?.closest("input:not([type=range]),textarea,select,[contenteditable=true]"))return;
      if(runBack(10)){e.preventDefault();return;}
      if(app.fs){e.preventDefault();app.setFs(false);return;}
      if(document.fullscreenElement){e.preventDefault();void document.exitFullscreen();return;}
      if(runBack()){e.preventDefault();return;}
      if(app.stack.length){e.preventDefault();app.pop();}
      else if(target instanceof HTMLInputElement && target.type === "range"){e.preventDefault();target.blur();}
      return;
    }
    if(target?.closest("input,textarea,select,[contenteditable=true]"))return;
    if(e.key==="/"){e.preventDefault();app.setTab("search");}
    else if(!e.repeat&&e.key==="5")app.openSettings();
    else if(!e.repeat&&["1","2","3","4"].includes(e.key))app.setTab(tabOrder[Number(e.key)-1]);
  };window.addEventListener("keydown",fn);return()=>window.removeEventListener("keydown",fn);},[app.pop,app.setTab,app.openSettings,app.fs,app.stack.length,isTv]);
  return <div ref={root} className={`absolute inset-0 flex flex-col bg-canvas win-root plat-${isTv ? "tv" : app.platform === "harmony" ? "android" : app.platform}`} data-shared-canvas={sharedCanvas || undefined} data-card-columns={app.cardColumns || undefined}
    data-tv={isTv || undefined}
    data-desktop-tv={app.desktopTvMode || undefined}
    data-mobile-dock={showMobileNav || undefined}
    data-motion-level={app.motionLevel}
    data-nav-size={app.navSize}
    onFocusCapture={remoteAvailable ? event => focusRemoteField(event.target) : undefined}
    onBlurCapture={remoteAvailable ? event => blurRemoteField(event.target) : undefined}
    onClickCapture={event => {
      event.currentTarget.dataset.input = event.detail > 0 ? "pointer" : "keyboard";
      trigger.current = event.target instanceof Element ? event.target.closest("button") : null;
    }}
    style={{
      "--hg-button-motion": `${motion.button}ms`,
      "--hg-page-motion": `${motion.page}ms`,
      "--hg-dialog-enter": `${motion.dialogEnter}ms`,
      "--hg-dialog-exit": `${motion.dialogExit}ms`,
      "--hg-dialog-opacity": motion.opacity,
      "--hg-dialog-transform": dialogTransform(motion),
      ...(isMobile && !isTv?{"--sat":"max(env(safe-area-inset-top), 12px)","--sab":nativeDock
        ? "var(--mobile-dock-inset, max(env(safe-area-inset-bottom), 8px))" : "max(env(safe-area-inset-bottom), 16px)"}:{}),
      ...(app.cardColumns?{"--hg-card-cols":app.cardColumns}:{}),
    } as React.CSSProperties}>
    {(!isMobile || isTv)&&!app.watching&&(!isTv || !top || top.kind === "settings")&&<DesktopTitleBar/>}
    <div className="relative flex-1 min-h-0 flex hg-app-body"><main className={`relative flex-1 min-w-0 overflow-hidden win-main ${app.watching?"is-watching-main":app.theater?"is-theater-main":""}`}>
      <div className="absolute inset-0" data-route-surface={app.tab==="home"&&!top||undefined} inert={app.tab!=="home"||!!top} hidden={app.tab!=="home"||!!top}>
        <ImmersiveHome active={app.tab==="home"&&!top} open={open} manage={manage} settings={app.openSettings}/>
      </div>
      {(app.tab==="category"||visitedTabs.category)&&<div className="absolute inset-0" data-route-surface={app.tab==="category"&&!top||undefined} inert={app.tab!=="category"||!!top} hidden={app.tab!=="category"||(!!top&&top.kind!=="media")||smartSettingsOpen}>
        <PluginCategory open={open} manage={manage} openContent={(kind,pluginId)=>app.push({kind,pluginId})}/>
      </div>}
      {(app.tab==="search"||visitedTabs.search)&&<div className="absolute inset-0" data-route-surface={app.tab==="search"&&!top||undefined} inert={app.tab!=="search"||!!top} hidden={app.tab!=="search"||(!!top&&top.kind!=="media")||smartSettingsOpen}>
        <PluginSearch open={open} manage={()=>manage()} active={app.tab==="search"&&!canvasPage}/>
      </div>}
      {(app.tab==="profile"||visitedTabs.profile)&&<div className="absolute inset-0" data-route-surface={app.tab==="profile"&&!top||undefined} inert={app.tab!=="profile"||!!top} hidden={app.tab!=="profile"||(!!top&&top.kind!=="media")||smartSettingsOpen}>
        <LibraryPage open={open} active={app.tab==="profile"&&!top}/>
      </div>}
      {app.stack.map((page,i)=><div key={page.key} data-route-surface={page===top||undefined} data-tv-scope={isTv&&page===top&&app.watching||undefined} data-tv-local={remoteAvailable&&(page.kind==="settings"||page.kind==="plugins")||undefined} inert={remoteAvailable&&page!==top} className={`absolute inset-0 ${page.kind==="media"?"":"bg-bg"} ${i===app.stack.length-1?"z-30":i===app.stack.length-2&&top?.kind==="media"&&!app.watching?"pointer-events-none":"invisible pointer-events-none"}`}>
        {page.kind==="plugins" ? <Plugins onBack={app.pop} focusId={page.focusId} importResultId={page.importResultId} remoteImport={page.remoteImport}/>
          : page.kind==="settings" ? <ApplicationSettings active={page === top} managePlugins={()=>manage()}
            setDesktopTvMode={setDesktopTvMode} changingTvMode={changingTvMode}
            tvRemoteEnabled={remote.enabled} openTvRemote={()=>setRemoteOpen(true)}/>
          : page.kind==="cacheSettings" ? <CacheSettings onBack={app.pop}/>
          : page.kind==="openMedia" ? <OpenMedia active={page===top} onBack={app.pop}/>
          : page.kind==="downloads" ? <DownloadsPage active={page===top} onBack={app.pop}/>
          : page.kind==="remoteSmart" ? <SmartRemoteSettings onBack={app.pop}/>
          : page.kind==="remoteSearch" ? <PluginSearch open={open} manage={()=>manage()} active={page === canvasPage} initialQuery={page.query}/>
          : page.kind==="media" ? <MediaPage pluginId={page.pluginId} mediaId={page.mediaId} item={page.item} start={page.start} reportHandoff={handoff.report} onBack={app.pop} manage={manage} active={i===app.stack.length-1} onSwitch={(pluginId,mediaId,start)=>app.replace({kind:"media",pluginId,mediaId,start})}/>
          : <ContentRoute page={page} active={i===app.stack.length-1}/>}
      </div>)}
      {host.authPrompt&&<div className="hpp-global-auth" role="status"><span>{host.authPrompt.message}</span><Button size="sm" onClick={()=>manage(host.authPrompt?.id)}>去登录</Button><Button size="sm" onClick={host.clearAuth}>关闭</Button></div>}
      {!top && (host.pluginUpdates.running ? (
        <div className="hpp-global-updates" role="status">
          <span>{host.pluginUpdates.running.kind === "check" ? "正在后台检查更新" : "正在后台更新插件"} {host.pluginUpdates.running.completed} / {host.pluginUpdates.running.total}</span>
          <Button size="sm" disabled={host.pluginUpdates.running.stopping} onClick={host.pluginUpdates.cancel}>{host.pluginUpdates.running.stopping ? "取消中" : "取消"}</Button>
        </div>
      ) : pendingUpdates(host.updates).length > 0 && (
        <div className="hpp-global-updates" role="status">
          <span>{pendingUpdates(host.updates).length} 个插件有更新{host.updates.policy.autoInstall ? "，将在播放结束后安装" : ""}</span>
          <div className="hpp-toast-actions">
            <Button size="sm" onClick={() => void host.pluginUpdates.install(pendingUpdates(host.updates).map(item => item.id), "all", "updates:install-all")}>后台更新</Button>
            <Button size="sm" onClick={() => { const pending = pendingUpdates(host.updates); manage(pending.length === 1 ? pending[0].id : undefined); }}>查看更新</Button>
          </div>
        </div>
      ))}
      <div className="hpp-toast-stack">
        <PluginImportToast result={host.pluginImport.result} onView={app.openPluginImport}/>
        <PluginUpdateToast result={host.pluginUpdates.result} onInstall={ids => void host.pluginUpdates.install(ids, "all", "updates:install-all")} onView={() => manage()}/>
      </div>
    </main></div>
    {showMobileNav&&<MainNavigation mobile/>}
    {handoff.prompt}
    {remoteOpen&&!remote.approval&&<TvRemotePanel remote={remote} onClose={()=>setRemoteOpen(false)}/>}
    {remote.approval&&<TvPairingPrompt key={remote.approval.id} approval={remote.approval} onRequestEnd={()=>setRemoteOpen(false)}/>}
    {app.platform==="windows"&&<ResizeHandles/>}
  </div>;
}
function ContentRoute({ page, active }: { page: Extract<import("./store").Page, { kind: "live" | "articles" | "article" | "feed" }>; active: boolean }) {
  const host = useHost(), app = useStore(), plugin = host.sources.find(p => p.meta.id === page.pluginId);
  if (!plugin) return <BrowseFrame title="来源不可用" tools={<Button size="sm" onClick={app.pop}>返回</Button>}><p>请重新启用该来源。</p></BrowseFrame>;
  const key = plugin.meta.id + plugin.revision;
  const manage = (id?: string) => { host.clearAuth(); app.push({ kind: "plugins", focusId: id ?? plugin.meta.id }); };
  if (page.kind === "feed") return <FeedPage key={key} plugin={plugin} active={active} onBack={app.pop} openMedia={mediaId => app.push({ kind: "media", pluginId: plugin.meta.id, mediaId })}/>;
  if (page.kind === "live") return <LivePage key={key} plugin={plugin} active={active} onBack={app.pop} manage={manage}/>;
  if (page.kind === "articles") return <ArticleList key={key} plugin={plugin} onBack={app.pop} open={articleId => app.push({ kind: "article", pluginId: plugin.meta.id, articleId })} manage={manage}/>;
  return <ArticlePage key={key + page.articleId} plugin={plugin} articleId={page.articleId} active={active} onBack={app.pop} openMedia={mediaId => app.push({ kind: "media", pluginId: plugin.meta.id, mediaId })}/>;
}
function MediaPage({pluginId,mediaId,item,onBack,manage,active,start,onSwitch,reportHandoff}: {pluginId:string;mediaId:string;item?:MediaItem;onBack:()=>void;manage:()=>void;active:boolean;start?:SourceStart | HandoffStart;reportHandoff: ReturnType<typeof usePlaybackHandoffReceiver>["report"];onSwitch:(pluginId:string,mediaId:string,start?:SourceStart)=>void}) {
  const host=useHost(),plugin=host.sources.find(p=>p.meta.id===pluginId);
  return plugin?<PluginMediaDetail key={pluginId+mediaId+plugin.revision} plugin={plugin} mediaId={mediaId} entryItem={item} onBack={onBack} manage={manage} active={active} start={start} reportHandoff={reportHandoff} onSwitch={onSwitch}/>:<BrowseFrame title="来源不可用" tools={<Button size="sm" onClick={onBack}>返回</Button>}><p>请重新导入或启用该作品的数据源。</p><Button size="sm" onClick={manage}>管理插件</Button></BrowseFrame>;
}
