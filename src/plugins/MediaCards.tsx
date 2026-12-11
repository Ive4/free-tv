import { IPlayF } from "../icons";
import { useEffect, useRef, useState } from "react";
import CoverImage from "../components/CoverImage";
import type { ImageRef, MediaItem } from "./protocol";
import { pluginCommand, releaseMedia } from "./client";

export interface PreparedAssets {
  urls: string[];
  pending: boolean;
  failed: boolean;
}

const EMPTY_URLS: string[] = [];

export function usePreparedAssets(pluginId: string, assets: ImageRef[]): PreparedAssets {
  const encoded = JSON.stringify(assets);
  const requestKey = pluginId && assets.length ? `${pluginId}\0${encoded}` : "";
  const [refreshTick, setRefreshTick] = useState(0);
  const [state, setState] = useState<{ key: string; urls: string[]; failed: boolean }>({
    key: "",
    urls: EMPTY_URLS,
    failed: false,
  });
  const activeRef = useRef<{ requestKey: string; sessions: string[] }>({
    requestKey: "",
    sessions: [],
  });

  useEffect(() => {
    if (!requestKey) return;
    const refresh = () => setRefreshTick(tick => tick + 1);
    window.addEventListener("hpp.changed", refresh);
    window.addEventListener("hpp.proxy.changed", refresh);
    return () => {
      window.removeEventListener("hpp.changed", refresh);
      window.removeEventListener("hpp.proxy.changed", refresh);
    };
  }, [requestKey]);

  useEffect(() => () => {
    for (const id of activeRef.current.sessions) releaseMedia(id);
    activeRef.current = { requestKey: "", sessions: [] };
  }, []);

  useEffect(() => {
    let disposed = false;
    if (activeRef.current.requestKey !== requestKey) {
      for (const id of activeRef.current.sessions) releaseMedia(id);
      activeRef.current = { requestKey: "", sessions: [] };
      setState(prev => (prev.key ? { key: "", urls: EMPTY_URLS, failed: false } : prev));
    }
    if (!requestKey) return;

    const preparedAssets: ImageRef[] = JSON.parse(encoded);
    const nextSessions: string[] = [];
    void (async () => {
      const result: string[] = [];
      for (let start = 0; start < preparedAssets.length; start += 200) {
        const r = await pluginCommand<{ sessionId: string; urls: string[] }>("assets.prepare", {
          id: pluginId,
          assets: preparedAssets.slice(start, start + 200),
          cacheArtwork: true,
        });
        if (disposed) {
          releaseMedia(r.sessionId);
          for (const id of nextSessions) releaseMedia(id);
          return;
        }
        nextSessions.push(r.sessionId);
        result.push(...r.urls);
      }
      if (!disposed) {
        const previousSessions = activeRef.current.sessions;
        activeRef.current = { requestKey, sessions: nextSessions };
        setState({ key: requestKey, urls: result, failed: false });
        for (const id of previousSessions) releaseMedia(id);
      } else {
        for (const id of nextSessions) releaseMedia(id);
      }
    })().catch(() => {
      for (const id of nextSessions) releaseMedia(id);
      if (!disposed) {
        for (const id of activeRef.current.sessions) releaseMedia(id);
        activeRef.current = { requestKey: "", sessions: [] };
        setState({ key: requestKey, urls: EMPTY_URLS, failed: true });
      }
    });

    return () => {
      disposed = true;
    };
  }, [pluginId, requestKey, refreshTick]);

  if (!requestKey) return { urls: EMPTY_URLS, pending: false, failed: false };
  if (state.key !== requestKey) return { urls: EMPTY_URLS, pending: true, failed: false };
  return { urls: state.urls, pending: false, failed: state.failed };
}

export function useAssetUrls(pluginId: string, assets: ImageRef[]) {
  return usePreparedAssets(pluginId, assets).urls;
}
export default function MediaCards({ pluginId, items, open, landscape=false }: {pluginId:string;items:MediaItem[];open:(item:MediaItem)=>void;landscape?:boolean}) {
  const assets=items.flatMap(i=>(landscape?i.backdrop||i.cover:i.cover)?[landscape?i.backdrop||i.cover!:i.cover!]:[]);
  const { urls, pending } = usePreparedAssets(pluginId, assets);
  let n=0;
  return <div className={`hpp-cards ${landscape?"hpp-landscape":""}`}>{items.map((item,index)=>{
    const asset=landscape?item.backdrop||item.cover:item.cover;
    const cover=asset?urls[n++]:undefined;
    return <button className="hpp-media-card" key={`${item.id}-${index}`} onClick={()=>open(item)}><div className="hpp-poster"><CoverImage src={cover} pending={!!asset && pending} loading="lazy"/>{item.badge&&<small>{item.badge}</small>}</div><strong>{item.title}</strong><p>{[item.year,item.type,item.episodeCount?`${item.episodeCount} 集`:null].filter(Boolean).join(" · ")}</p></button>;
  })}</div>;
}

export function RowCard({ v, onOpen, cover, coverPending }: { v: MediaItem; onOpen: () => void; cover?: string; coverPending?: boolean }) {
  return (
    <button onClick={onOpen} className="legacy-row-card w-[104px] shrink-0 text-left snap-start pressable group">
      <div className="relative w-full rounded-(--r-sm) overflow-hidden bg-s1 elev-1" style={{ paddingTop: "133%" }}>
        <CoverImage src={cover} pending={coverPending} loading="lazy" className="absolute inset-0 w-full h-full object-cover"/>
        <div className="absolute inset-x-0 bottom-0 h-1/2 bg-gradient-to-t from-black/75 to-transparent" />
        <span className="absolute top-1.5 left-1.5 px-1.5 py-0.5 rounded-md text-[8.5px] font-bold brand-grad">
          {v.badge || (v.status === "finished" ? "完结" : v.episodeCount ? `${v.episodeCount}集` : v.type || "")}
        </span>
        <span className="absolute bottom-1.5 right-1.5 flex items-center gap-0.5 text-[9px] font-semibold text-white/90 tsh"><IPlayF size={9} />{v.stats?.plays ?? ""}</span>
      </div>
      <div className="mt-1.5 text-[11.5px] font-medium text-on clamp-1 leading-tight">{v.title}</div>
      <div className="text-[10px] text-mut clamp-1 mt-0.5">{v.tags?.slice(0, 2).join(" · ")}</div>
    </button>
  );
}


export function MediaRow({pluginId,items,open}:{pluginId:string;items:MediaItem[];open:(item:MediaItem)=>void}) {
  const { urls, pending } = usePreparedAssets(pluginId, items.flatMap(i => i.cover ? [i.cover] : []));
  let index = 0;
  return <>{items.map(item => <RowCard key={item.id} v={item} cover={item.cover ? urls[index++] : undefined} coverPending={!!item.cover && pending} onOpen={() => open(item)} />)}</>;
}
