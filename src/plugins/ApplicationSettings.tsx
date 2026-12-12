import ProxySettings from "./ProxySettings";
import { CacheSettingsEntry } from "./CacheSettings";
import { playbackSources, SourcePicker, type SourcePickerOpening } from "./ImmersiveHome";
import { IPlugin, IChevR, IGrid, IHome, IMoon, ISun, IVolMute, IPlayF, IRefresh, IHeart, IHist, IInfo, ISparkF, ITelevision, ISquare, ISource, INext, IShuffle, ILayers, ITimer, IDownload, IEye, IShield, IMore, IPhone } from "../icons";
import type { ReactNode } from "react";
import { Button, GlassNativeSelect, Panel, Toggle } from "../components/ui";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { checkAppUpdate, type AppRelease } from "../appUpdates";
import { isNavSize, NAV_SIZES, useStore, type Tab } from "../store";
import { isMotionLevel, MOTION_PRESETS } from "../motion";
import { APP_VERSION, isAndroidTv, isMobile, platform } from "../environment";
import { useHost } from "./HostContext";
import { Notice } from "./BrowsePages";
import { pluginError } from "./client";
import { usePluginRequests } from "./usePluginRequests";
import { pendingUpdates, type UpdatePolicy } from "./updateClient";
import { DEFAULT_SOURCE_CHECK_QUERY, MAX_SOURCE_CHECK_CONCURRENCY, MAX_SOURCE_CHECK_TIMEOUT, SOURCE_CHECK_AUTO_DAYS_OPTIONS } from "./useSourceChecks";
import { Setting } from "./Setting";
import { LibrarySyncSetting } from "./LibrarySync";
import { phoneCommand, type Devices } from "../remote/phoneClient";
import { GlassInput } from "../components/liquid-glass/glass-input";
import { useGlassPreferences } from "../components/liquidGlassSupport";
import "./cinema-management.css";
export default function ApplicationSettings({ managePlugins, setDesktopTvMode, changingTvMode, tvRemoteEnabled, openTvRemote, active = true }: {
  managePlugins: () => void;
  setDesktopTvMode: (on: boolean) => Promise<void>;
  changingTvMode: boolean;
  tvRemoteEnabled: boolean;
  openTvRemote: () => void;
  active?: boolean;
}) {
  useGlassPreferences();
  const app = useStore(), host = useHost(), [error, setError] = useState("");
  const [picker, setPicker] = useState<SourcePickerOpening>(null);
  const [smartEnabled, setSmartEnabled] = useState<boolean | null>(null);
  const available = playbackSources(host.discoverySources), selected = available.filter(p => host.prefs.homeIds.includes(p.meta.id));
  const request = usePluginRequests(), [resolverPrefs, setResolverPrefs] = useState<Record<string, string>>({}), [clearingKey, setClearingKey] = useState<string | null>(null);
  const clearing = clearingKey !== null;
  useEffect(() => { let live = true; void request<Record<string, string>>("resolver.preferences.get").then(p => { if (live) setResolverPrefs(p); }).catch(e => { if (live) setError(pluginError(e)); }); return () => { live = false; }; }, [request]);
  useEffect(() => {
    if (!isMobile || app.isTv || !active) return;
    let live = true;
    const refresh = () => {
      void phoneCommand<Devices>({ kind: "list", refresh: false }).then(value => {
        if (live) setSmartEnabled(value.smart);
      }).catch(() => {});
    };
    refresh();
    window.addEventListener("hghub.remoteCapabilities", refresh);
    return () => { live = false; window.removeEventListener("hghub.remoteCapabilities", refresh); };
  }, [app.isTv, active]);
  const updates = pendingUpdates(host.updates).length;
  const clearResolver = async (site?: string) => {
    setClearingKey(site ? `site:${site}` : "all"); setError("");
    try {
      await request(site ? "resolver.preferences.set" : "resolver.preferences.clear", site ? { host: site, pluginId: null } : {});
      setResolverPrefs(await request<Record<string, string>>("resolver.preferences.get"));
    } catch (error) { setError(pluginError(error)); } finally { setClearingKey(null); }
  };
  const updatePolicy = async (changes: Partial<UpdatePolicy>) => {
    setClearingKey("policy"); setError("");
    try { await request("updates.policy.set", { ...host.updates.policy, ...changes }); await host.refreshUpdates(); }
    catch (e) { setError(pluginError(e)); } finally { setClearingKey(null); }
  };
  const gridRef = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const grid = gridRef.current;
    if (!grid) return;
    const layout = () => {
      const style = getComputedStyle(grid);
      const isGrid = style.display === "grid";
      const columns = isGrid ? style.gridTemplateColumns.split(/\s+/).filter(Boolean).length : 1;
      const groups = Array.from(grid.children).filter(
        (child): child is HTMLElement => child instanceof HTMLElement && child.classList.contains("refined-settings-group"),
      );
      if (!isGrid || columns <= 1) {
        delete grid.dataset.masonry;
        for (const el of groups) el.style.gridRowEnd = "";
        return;
      }
      grid.dataset.masonry = "true";
      const gap = Number.parseFloat(style.columnGap) || 18;
      const rowUnit = 4;
      for (const el of groups) {
        const span = `span ${Math.max(1, Math.ceil((el.getBoundingClientRect().height + gap) / rowUnit))}`;
        if (el.style.gridRowEnd !== span) el.style.gridRowEnd = span;
      }
    };
    layout();
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(() => layout());
    if (observer) {
      observer.observe(grid);
      for (const child of grid.children) {
        if (child instanceof HTMLElement && child.classList.contains("refined-settings-group")) observer.observe(child);
      }
    }
    const onToggle = () => layout();
    grid.addEventListener("toggle", onToggle, { capture: true });
    let live = true;
    void document.fonts?.ready.then(() => { if (live) layout(); });
    return () => {
      live = false;
      observer?.disconnect();
      grid.removeEventListener("toggle", onToggle, { capture: true });
    };
  }, []);
  const navSizeLabel = isMobile && !app.isTv ? "底部菜单大小" : "头顶菜单大小";
  return <div className={"absolute inset-0 flex flex-col legacy-settings refined-page cinema-settings cinema-management"+(isMobile&&!app.isTv?" refined-mobile":"")}>
    <div className="cinema-settings-scroll flex-1 min-h-0 scroll-y"><Notice error={error||app.error}/><div ref={gridRef} className="refined-settings-grid">
      <Section title="外观" className="settings-appearance"><Setting remoteConfirm icon={app.theme==="dark"?<IMoon size={16}/>:<ISun size={16}/>} title="深色外观" description="切换应用的深色与浅色外观"><Toggle label="深色外观" on={app.theme==="dark"} onChange={on=>app.setTheme(on?"dark":"light")}/></Setting>
        <Setting icon={<ISparkF size={16}/>} title="界面动效">
          <GlassNativeSelect className="settings-select" aria-label="界面动效" value={app.motionLevel} onChange={event => {
            const level = event.currentTarget.value;
            if (isMotionLevel(level)) app.setMotionLevel(level);
          }}>
            {Object.entries(MOTION_PRESETS).map(([value, option]) => <option key={value} value={value}>{option.label}</option>)}
          </GlassNativeSelect>
        </Setting>
        <Setting icon={<IMore size={16}/>} title={navSizeLabel}>
          <GlassNativeSelect className="settings-select" aria-label={navSizeLabel} value={app.navSize} onChange={event => {
            const size = event.currentTarget.value;
            if (isNavSize(size)) app.setNavSize(size);
          }}>
            {Object.entries(NAV_SIZES).map(([value, option]) => <option key={value} value={value}>{option.label}</option>)}
          </GlassNativeSelect>
        </Setting>
        <Setting icon={<IGrid size={16}/>} title="每行卡片数"><GlassNativeSelect className="settings-select" aria-label="每行卡片数" value={app.cardColumns} onChange={e=>app.setCardColumns(Number(e.target.value))}><option value={0}>自动</option>{[4,5,6,7,8].map(n=><option value={n} key={n}>{n}</option>)}</GlassNativeSelect></Setting>
        <Setting icon={<ILayers size={16}/>} title="分类方式">
          <GlassNativeSelect className="settings-select" aria-label="分类方式" value={host.prefs.categoryMode}
            onChange={e => host.setPrefs({ categoryMode: e.target.value === "type" ? "type" : "source" })}>
            <option value="source">按片源</option>
            <option value="type">按视频类型</option>
          </GlassNativeSelect>
        </Setting>
        <Setting icon={<IHome size={16}/>} title="启动后打开"><GlassNativeSelect className="settings-select" aria-label="启动后打开" value={app.startPage} onChange={e=>app.setStartPage(e.target.value as Tab)}><option value="home">首页</option><option value="search">搜索</option><option value="category">分类</option><option value="profile">我的</option></GlassNativeSelect></Setting>
        {!isMobile&&<Setting icon={<ISquare size={16}/>} title="记住窗口位置和大小" description="下次启动恢复上次关闭时的窗口">
          <Toggle label="记住窗口位置和大小" on={app.rememberWindow === true} disabled={app.rememberWindow === null || app.windowPreferencePending}
            onChange={on=>void app.setRememberWindow(on).catch(e=>setError(pluginError(e)))}/>
        </Setting>}
      </Section>
      <Section title="插件">
        <button type="button" className="settings-entry" data-tv-remote-confirm="" onClick={managePlugins} aria-label="插件中心">
          <Setting
            icon={<IPlugin size={16}/>}
            title="插件中心"
            description={updates > 0 ? `${updates} 个插件有更新` : host.pluginList.kind === "ready" ? `已安装 ${host.plugins.length} 个插件 · 导入与管理` : "导入、管理来源与解析器"}
          >
            <IChevR size={16}/>
          </Setting>
        </button>
      </Section>
      <Section title="播放">
        <Setting icon={<IPlayF size={16}/>} title="首页自动播放"><Toggle label="首页自动播放" on={host.prefs.homeAutoPlay} onChange={homeAutoPlay=>host.setPrefs({homeAutoPlay})}/></Setting>
        <button type="button" className="settings-entry" onClick={event=>setPicker(event.detail>0?"pointer":"keyboard")} aria-haspopup="dialog"><Setting icon={<ISource size={16}/>} title="首页播放片源" description={host.prefs.homeMode==="all"?`全部片源 · ${available.length} 个`:host.prefs.homeMode==="single"?selected[0]?.meta.name||"尚未选择片源":`已选择 ${selected.length} 个片源`}><IChevR size={16}/></Setting></button>
        <Setting icon={<IVolMute size={16}/>} title="启动时静音" description="开启后，下次启动时静音"><Toggle label="启动时静音" on={app.muteOnStartup} onChange={app.setMuteOnStartup}/></Setting>
        <Setting icon={<INext size={16}/>} title="自动播放下一条" description="播完后继续下一集或下一部作品"><Toggle label="自动播放下一条" on={host.prefs.autoNext} onChange={autoNext=>host.setPrefs({autoNext})}/></Setting>
        <Setting icon={<IShuffle size={16}/>} title="播放失败后尝试其他播放流" description="当前来源的播放流用尽后，尝试从已关联来源续播"><Toggle label="播放失败后尝试其他播放流" on={host.prefs.playbackFallback} onChange={playbackFallback=>host.setPrefs({playbackFallback})}/></Setting>
        {isTauri() && !isAndroidTv && (platform === "android" || platform === "ios") &&
          <Setting icon={<IPlayF size={16}/>} title="后台播放" description="锁屏或切到其他应用时继续播放支持的媒体">
            <Toggle label="后台播放" on={host.prefs.backgroundPlayback} onChange={backgroundPlayback => host.setPrefs({backgroundPlayback})}/>
          </Setting>}
      </Section>
      <Section title="插件与内容">
        <Setting icon={<IPlayF size={16}/>} title="媒体文件与地址">
          <Button className="settings-action" onClick={() => app.push({kind:"openMedia"})}>打开</Button>
        </Setting>
        <Setting icon={<ILayers size={16}/>} title="检测并发数" description="同时检测或批量导入的插件数量。下次执行时生效。">
          <GlassNativeSelect className="settings-select" aria-label="检测并发数" value={host.prefs.sourceCheckConcurrency}
            onChange={event => host.setPrefs({ sourceCheckConcurrency: Number(event.target.value) })}>
            {Array.from({ length: MAX_SOURCE_CHECK_CONCURRENCY }, (_, index) => <option key={index + 1}>{index + 1}</option>)}
          </GlassNativeSelect>
        </Setting>
        <Setting icon={<ITimer size={16}/>} title="检测超时" description="每个片源的检测时限。下次检测时生效。">
          <GlassNativeSelect className="settings-select" aria-label="检测超时" value={host.prefs.sourceCheckTimeoutSec}
            onChange={event => host.setPrefs({ sourceCheckTimeoutSec: Number(event.target.value) })}>
            {Array.from({ length: MAX_SOURCE_CHECK_TIMEOUT }, (_, index) => <option key={index + 1} value={index + 1}>{index + 1} 秒</option>)}
          </GlassNativeSelect>
        </Setting>
        <Setting icon={<IRefresh size={16}/>} title="自动检测周期" description="到期自动检测片源并同步无效与恢复状态。">
          <GlassNativeSelect className="settings-select" aria-label="自动检测周期" value={host.prefs.sourceCheckAutoDays}
            onChange={event => host.setPrefs({ sourceCheckAutoDays: Number(event.target.value) })}>
            {SOURCE_CHECK_AUTO_DAYS_OPTIONS.map(days => (
              <option key={days} value={days}>{days === 0 ? "关闭" : `每 ${days} 天`}</option>
            ))}
          </GlassNativeSelect>
        </Setting>
        <Setting icon={<ISource size={16}/>} title="默认搜索测试词" description="逗号分隔，依次回退。单插件可单独覆盖。">
          <GlassInput size="sm" className="settings-input w-[136px] max-w-full" type="text" aria-label="默认搜索测试词" maxLength={200}
            value={host.prefs.sourceCheckDefaultQuery}
            placeholder={DEFAULT_SOURCE_CHECK_QUERY}
            onValueChange={value => host.setPrefs({ sourceCheckDefaultQuery: value })}
            onBlur={event => {
              const trimmed = event.target.value.trim();
              if (!trimmed) host.setPrefs({ sourceCheckDefaultQuery: DEFAULT_SOURCE_CHECK_QUERY });
            }}/>
        </Setting>
        <Setting icon={<IRefresh size={16}/>} title="启动时自动检查插件更新" description="同一地址的自动检查至少间隔 24 小时"><Toggle label="启动时自动检查插件更新" on={host.updates.policy.checkOnStartup} disabled={clearing} onChange={checkOnStartup=>void updatePolicy({checkOnStartup})}/></Setting>
        <Setting icon={<IDownload size={16}/>} title="自动安装插件更新" description="在当前播放结束后安装更高版本"><Toggle label="自动安装插件更新" on={host.updates.policy.autoInstall} disabled={clearing} onChange={autoInstall=>void updatePolicy({autoInstall})}/></Setting>
        <Setting icon={<IEye size={16}/>} title="显示成人内容" description="控制来源中的成人内容展示"><Toggle label="显示成人内容" on={host.prefs.mature} onChange={mature=>host.setPrefs({mature})}/></Setting>
      </Section>
      <Section title="本地数据"><Setting icon={<IHeart size={16}/>} title="本地片库" description={`${host.library.filter(e=>e.favorite).length} 部收藏 · ${host.library.filter(e=>e.lastProgress).length} 条观看记录`}/>
        <LibrarySyncSetting active={active}/>
        <details className="hpp-resolver-preferences" aria-label="解析器站点偏好">
          <summary className="settings-entry">
            <Setting icon={<IHist size={16}/>} title="解析器站点偏好"><IChevR size={16} className="settings-disclosure-arrow"/></Setting>
          </summary>
          <div className="flex flex-col gap-2 p-3.5 text-[13px] text-mut">
            {Object.entries(resolverPrefs).map(([site, id]) => <div className="flex items-center gap-3" key={site}>
              <span className="min-w-0 flex-1 break-all">{site} · {host.plugins.find(p=>p.meta.id===id)?.meta.name||id}</span>
              <Button className="settings-action shrink-0" aria-label={`忘记 ${site} 的解析器`} loading={clearingKey === `site:${site}`} disabled={clearing} onClick={()=>void clearResolver(site)}>忘记</Button>
            </div>)}
            {!Object.keys(resolverPrefs).length && <p>暂无记住的站点。</p>}
            <Button className="settings-action self-end" loading={clearingKey === "all"} disabled={clearing || !Object.keys(resolverPrefs).length} onClick={()=>void clearResolver()}>清空</Button>
          </div>
        </details>
      </Section>
      <Section title="网络">
        {!isMobile && <Setting icon={<ITelevision size={16}/>} title="电视模式" description="允许手机配对和遥控这台电脑">
          <Toggle label="电视模式" on={app.desktopTvMode} disabled={changingTvMode}
            onChange={on=>void setDesktopTvMode(on).catch(e=>setError(pluginError(e)))}/>
        </Setting>}
        {(app.isTv || app.desktopTvMode) && <button type="button" className="settings-entry" data-tv-local aria-haspopup="dialog" onClick={openTvRemote}>
          <Setting icon={<IPhone size={16}/>} title="手机遥控" description={tvRemoteEnabled ? "已开启" : "已关闭"}>
            <IChevR size={16}/>
          </Setting>
        </button>}
        <ProxySettings/>
        <Setting icon={<IShield size={16}/>} title="严格安全模式" description="用于插件与媒体请求。自建服务需要访问局域网时可关闭。"><Toggle label="严格安全模式" on={app.strictSecurity} disabled={!app.strictSecurityReady||app.securityPending} onChange={on=>void app.setStrictSecurity(on).catch(e=>setError(pluginError(e)))}/></Setting>
      </Section>
      <Section title="存储">
        <CacheSettingsEntry/>
      </Section>
      {isMobile && !app.isTv && <Section title="智能">
        <button type="button" className="settings-entry" onClick={() => app.push({ kind: "remoteSmart" })}>
          <Setting icon={<ISparkF size={16}/>} title="智能服务" description={smartEnabled === null ? "语音指令与离线语音" : smartEnabled ? "已开启" : "已关闭"}>
            <IChevR size={16}/>
          </Setting>
        </button>
      </Section>}
      <Section title="关于"><Setting icon={<IInfo size={16}/>} title={`FreeTV ${APP_VERSION}`} description="由用户自行导入内容源与解析器的插件视频播放器"/><AppUpdateSetting/></Section>
    </div></div>
    <SourcePicker opening={picker} plugins={available} close={()=>setPicker(null)} manage={managePlugins}/>
  </div>;
}

function AppUpdateSetting() {
  const [checking, setChecking] = useState(false), [opening, setOpening] = useState(false);
  const [message, setMessage] = useState("从 GitHub 检查正式版"), [error, setError] = useState("");
  const [release, setRelease] = useState<AppRelease | null>(null);
  const active = useRef<AbortController | null>(null);
  useEffect(() => () => { active.current?.abort(); active.current = null; }, []);
  const check = async () => {
    if (active.current) return;
    const controller = new AbortController();
    active.current = controller;
    setChecking(true); setError(""); setRelease(null); setMessage("正在检查更新…");
    const timeout = window.setTimeout(() => controller.abort(), 15_000);
    try {
      const result = await checkAppUpdate(APP_VERSION, controller.signal);
      if (active.current !== controller) return;
      setRelease(result);
      setMessage(result ? result.available ? `发现新版本 ${result.tag}` : `暂无更新 · 最新发布 ${result.tag}` : "暂无正式发布版本");
    } catch (e) {
      if (active.current !== controller) return;
      setMessage("检查未完成");
      setError(controller.signal.aborted ? "检查超时，请重试" : e instanceof Error ? e.message : "检查更新失败，请重试");
    } finally {
      window.clearTimeout(timeout);
      if (active.current === controller) { active.current = null; setChecking(false); }
    }
  };
  const open = async () => {
    if (!release || opening) return;
    setOpening(true); setError("");
    try { await invoke<void>("open_url", { url: release.url }); }
    catch { setError("无法打开浏览器，请重试"); }
    finally { setOpening(false); }
  };
  return <div>
    <Setting icon={<IRefresh size={16}/>} title="应用更新" description={<span role="status">{message}</span>}>
      <div className="flex flex-col items-stretch gap-2">
        {release?.available && <Button className="settings-action" variant="primary" loading={opening} disabled={checking} onClick={() => void open()}>{opening ? "打开中…" : "去下载"}</Button>}
        <Button className="settings-action" loading={checking} disabled={opening} onClick={() => void check()}>{checking ? "检查中…" : release ? "重新检查" : "检查更新"}</Button>
      </div>
    </Setting>
    {error && <div className="px-3.5 pb-3"><Notice error={error}/></div>}
  </div>;
}

// Reused Settings row/section structure from 5f88442.
function Section({title,children,className=""}:{title:string;children:ReactNode;className?:string}) {return <div className={`refined-settings-group ${className}`}><h2 className="text-[10.5px] font-semibold text-dim tracking-wide px-1 mb-1.5">{title}</h2><Panel as="section" className="divide-y divide-(--surface-border)">{children}</Panel></div>;}
