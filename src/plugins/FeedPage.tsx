import PluginMediaDetail from "./PluginMediaDetail";
import { Button } from "../components/ui";
import LoadingStatus from "../components/LoadingStatus";
import { useStore } from "../store";
import { useEffect, useMemo, useRef, useState } from "react";
import type { Episode, MediaDetail, MediaItem, Page } from "./protocol";
import { pluginCommand, pluginError, type InstalledPlugin } from "./client";
import { usePluginRequests } from "./usePluginRequests";
import { useHost, libraryKey, type LocalProgress } from "./HostContext";
import { Notice, useManualInvalidAction } from "./BrowsePages";
import SourceDiagnosisDialog, { type SourceDiagnosisContext } from "./SourceDiagnosisDialog";
import ContentPlayer from "./ContentPlayer";
import CommentsPanel from "./CommentsPanel";
import MediaInteractions from "./MediaInteractions";
import { pluginProgressReporter } from "./progressReporter";
import { IStar, IStarF, IMore, IClose } from "../icons";
import "./cinema-content.css";

export default function FeedPage({ plugin, onBack, active, openMedia }: {
  plugin: InstalledPlugin; onBack: () => void; active: boolean; openMedia: (mediaId: string) => void;
}) {
  const request = usePluginRequests(), host = useHost(), epoch = useRef(0), lock = useRef(false);
  const { marking, markError, markInvalid } = useManualInvalidAction(plugin, onBack);
  const [diagnosis, setDiagnosis] = useState<SourceDiagnosisContext | null>(null);
  const [page, setPage] = useState<Page<MediaItem> | null>(null), [index, setIndex] = useState(0);
  const [error, setError] = useState(""), [busy, setBusy] = useState(false);
  const failedCursor = useRef<string | undefined>(undefined), advanceAfterRetry = useRef(false);
  const load = async (cursor?: string, advance = false) => {
    if (lock.current) return;
    lock.current = true;
    const n = ++epoch.current; setBusy(true); setError("");
    failedCursor.current = cursor; advanceAfterRetry.current = advance;
    try {
      const result = await request<Page<MediaItem>>("call", { id: plugin.meta.id, method: "feed.list", args: { cursor, limit: 20 } });
      if (n !== epoch.current) return;
      const oldItems = cursor ? page?.items || [] : [], ids = new Set(oldItems.map(i => i.id));
      const added = result.items.filter(item => { if (ids.has(item.id)) return false; ids.add(item.id); return true; });
      setPage({ ...result, next: cursor && result.next === cursor ? null : result.next, items: [...oldItems, ...added] });
      if (!cursor) setIndex(0);
      else if (advance && added.length) setIndex(oldItems.length);
    } catch (e) {
      if (n === epoch.current && (e as { code?: string }).code !== "CANCELLED") setError(pluginError(e));
    } finally { if (n === epoch.current) { lock.current = false; setBusy(false); } }
  };
  useEffect(() => { void load(); return () => { epoch.current++; lock.current = false; request.cancelAll(); }; }, [plugin.meta.id, plugin.revision]);
  const next = () => {
    if (page && index + 1 < page.items.length) setIndex(index + 1);
    else if (page?.next) void load(page.next, true);
  };
  const previous = () => setIndex(i => Math.max(0, i - 1));
  const current = page?.items[index];
  const app=useStore();
  return <div className="legacy-home cinema-feed">
    {current ? <PluginMediaDetail key={current.id} plugin={plugin} mediaId={current.id}
      entryEpisodeId={current.entryEpisodeId} entryItem={current} active={active} onBack={onBack}
      manage={() => app.push({kind:"plugins",focusId:plugin.meta.id})}
      onSwitch={(pluginId,mediaId,start) => app.push({kind:"media",pluginId,mediaId,start})}
      presentation={{
        mode:"feed", title:current.title, queueIndex:index, total:page?.items.length,
        onNext:page?.next || index + 1 < (page?.items.length || 0) ? next : undefined,
        onPrevious:index ? previous : undefined,
      }}
    /> : <div className="cinema-feed-empty">
      <Button size="sm" onClick={onBack}>返回</Button>
      <div>
        <h1>{plugin.meta.name} · 信息流</h1>
        <Notice error={error || markError}/>
        {busy && <LoadingStatus media>正在读取信息流…</LoadingStatus>}
        {!busy && !error && <p>暂无信息流</p>}
        {!busy && <div className="cinema-content-actions">
          <Button size="sm" onClick={() => void load(failedCursor.current,advanceAfterRetry.current)}>重试信息流</Button>
          {!plugin.sourceInvalid && <>
            <Button size="sm" disabled={marking} onClick={() => setDiagnosis({ scene: "信息流", error: error || "暂无信息流", onRetry: () => void load(failedCursor.current, advanceAfterRetry.current) })}>诊断</Button>
            <Button size="sm" className="danger" disabled={marking} onClick={() => void markInvalid()}>设为无效片源</Button>
          </>}
        </div>}
      </div>
    </div>}
    {current && error && <div className="hpp-home-errors">
      <Notice error={error}/>
      <Button size="sm" disabled={busy} onClick={() => void load(failedCursor.current,advanceAfterRetry.current)}>重试信息流</Button>
    </div>}
    {diagnosis && (
      <SourceDiagnosisDialog
        key={plugin.meta.id}
        plugin={plugin}
        context={diagnosis}
        marking={marking}
        onClose={() => setDiagnosis(null)}
        onManage={id => {
          host.clearAuth();
          app.push({ kind: "plugins", focusId: id });
        }}
        onMarkInvalid={() => void markInvalid()}
      />
    )}
  </div>;
}

export function FeedEntry({plugin,item,active,onEnded,openMedia,immersive=false}:{plugin:InstalledPlugin;item:MediaItem;active:boolean;onEnded:()=>void;openMedia:(id:string)=>void;immersive?:boolean}) {
 const app=useStore();
 return <PluginMediaDetail plugin={plugin} mediaId={item.id} entryEpisodeId={item.entryEpisodeId} entryItem={item} active={active} manage={()=>app.push({kind:"plugins",focusId:plugin.meta.id})} onSwitch={(id,mediaId,start)=>app.push({kind:"media",pluginId:id,mediaId,start})} presentation={{mode:"feed",title:item.title,onNext:onEnded}}/>;
}
