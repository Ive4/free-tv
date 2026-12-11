import { useCallback, useEffect, useMemo, useState } from "react";
import { IHeartF, IPlayF } from "../icons";
import CoverImage from "../components/CoverImage";
import { usePreparedAssets } from "./MediaCards";
import type { ImageRef } from "./protocol";
import type { SearchGroup, SearchHit } from "./searchModel";
import type { InstalledPlugin } from "./client";
import { SourceTypeLabel, sourceType } from "./sourceGroups";

const count = (n: number) => n >= 10000 ? `${(n / 10000).toFixed(1).replace(/\.0$/, "")}万` : String(n);

type OpenGroup = (hits: readonly SearchHit[]) => void;
type Plugins = Record<string, InstalledPlugin>;
type PublishCovers = (batch: string, urls: readonly string[] | undefined) => void;

function CoverBatch({ pluginId, batch, assets, publish }: {
  pluginId: string; batch: string; assets: ImageRef[]; publish: PublishCovers;
}) {
  const { urls, pending } = usePreparedAssets(pluginId, assets);
  useEffect(() => {
    if (pending) return;
    publish(batch, urls);
    return () => publish(batch, undefined);
  }, [batch, pending, publish, urls]);
  return null;
}

function SearchPoster({ hit: { pluginId, item: v }, group, cover, coverPending, plugins, open }: {
  hit: SearchHit; group: SearchGroup; cover?: string; coverPending?: boolean; plugins: Plugins; open: OpenGroup;
}) {
  const name = plugins[pluginId].meta.name;
  const badge = v.badge || (v.status === "finished" ? "已完结" : v.episodeCount ? `更新至${v.episodeCount}集` : "");
  const plays = v.stats?.plays ?? v.stats?.hot;
  const sources = new Set(group.hits.map(hit => hit.pluginId)).size;
  const types = [...new Set(group.hits.map(hit => sourceType(plugins[hit.pluginId])))];
  return <button onClick={() => open(group.hits)}
    className="legacy-search-poster relative w-full overflow-hidden text-left bg-s1 elev-1 pressable block rounded-(--r-sm)">
    <div className="relative aspect-[3/4] overflow-hidden bg-s2 rounded-(--r-sm)">
    <CoverImage src={cover} pending={coverPending} loading="lazy" className="absolute inset-0 w-full h-full object-cover"/>

    {badge && <span className="absolute top-1.5 left-1.5 px-1.5 py-0.5 rounded-md text-[9px] font-bold brand-grad elev-1">{badge}</span>}
    {plays !== undefined && <span className="absolute top-1.5 right-1.5 flex items-center gap-0.5 px-1.5 py-0.5 rounded-md bg-black/45 backdrop-blur-sm text-[9px] font-semibold text-white/90"><IPlayF size={9}/>{count(plays)}</span>}
    <div className="search-origin-labels">{types.map(type => <SourceTypeLabel type={type} key={type}/>)}</div>
    </div>
    <div className="px-1 pb-2 pt-1.5">
      <div className="text-[13px] font-semibold text-on leading-snug clamp-2">{v.title}</div>
      {(v.year || v.tags?.length) && <p className="search-result-meta">{[v.year, ...(v.tags || []).slice(0, 3)].filter(Boolean).join(" · ")}</p>}
      <div className="flex items-center justify-between gap-1 mt-1">
        <span className="text-[11px] text-mut truncate">{v.author?.name || name}{sources > 1 ? ` · ${sources} 个来源` : ""}</span>
        {v.stats?.likes !== undefined && <span className="flex shrink-0 items-center gap-0.5 text-[11px] text-mut"><IHeartF size={10}/>{count(v.stats.likes)}</span>}
      </div>
      <div className="search-result-badges"><span>{name}{sources>1?` · ${sources} 个来源`:""}</span>{badge&&<span>{badge}</span>}</div>
    </div>
  </button>;
}

export default function SearchPosters({ groups, plugins, open, viewMode = "grid" }: {
  viewMode?: "grid" | "detail"; groups: readonly SearchGroup[]; plugins: Plugins; open: OpenGroup;
}) {
  const { posters, batches } = useMemo(() => {
    const assetsBySource = new Map<string, ImageRef[]>();
    const posters = groups.map(group => {
      const hit = group.hits.find(entry => entry.item.cover) ?? group.hits[0];
      const { cover } = hit.item;
      if (!cover) return { group, hit, coverIndex: undefined };
      const assets = assetsBySource.get(hit.pluginId) ?? [];
      const coverIndex = assets.length;
      assets.push(cover);
      assetsBySource.set(hit.pluginId, assets);
      return { group, hit, coverIndex };
    });
    const batches = new Map([...assetsBySource].map(([pluginId, assets]) =>
      [pluginId, { assets, key: JSON.stringify([pluginId, assets]) }]
    ));
    return { posters, batches };
  }, [groups]);
  const [covers, setCovers] = useState<ReadonlyMap<string, readonly string[]>>(new Map());
  const publish: PublishCovers = useCallback((batch, urls) => {
    setCovers(previous => {
      const next = new Map(previous);
      if (urls) next.set(batch, urls);
      else next.delete(batch);
      return next;
    });
  }, []);

  return <>
    <div className={`legacy-search-grid refined-results-${viewMode}`}>
      {posters.map(({ group, hit, coverIndex }) => {
        const batch = batches.get(hit.pluginId);
        const resolvedBatch = batch ? covers.get(batch.key) : undefined;
        const coverPending = coverIndex !== undefined && resolvedBatch === undefined;
        const cover = coverIndex !== undefined ? resolvedBatch?.[coverIndex] : undefined;
        return <SearchPoster key={group.key} group={group} hit={hit} cover={cover} coverPending={coverPending} plugins={plugins} open={open}/>;
      })}
    </div>
    {[...batches].map(([pluginId, { key, assets }]) =>
      <CoverBatch key={key} pluginId={pluginId} batch={key} assets={assets} publish={publish}/>
    )}
  </>;
}
