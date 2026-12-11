import { Button } from "../components/ui";
import { BrowseFrame, Notice, type OpenMedia } from "./BrowsePages";
import type { InstalledPlugin } from "./client";
import MediaCards from "./MediaCards";
import type { MediaItem } from "./protocol";
import { PageLoadMore, usePagedPlugin } from "./usePagedPlugin";
import "./cinema-content.css";

export type OpenSection = (pluginId: string, sectionId: string, title?: string) => void;
export default function SectionPage({ plugin, sectionId, title, open, onBack }: {
  plugin: InstalledPlugin; sectionId: string; title?: string; open: OpenMedia; onBack: () => void;
}) {
  const list = usePagedPlugin<MediaItem>({ plugin, method: "home.listSection", args: { sectionId } });
  return <BrowseFrame className="cinema-content-page" title={title || "分区列表"} tools={<Button size="sm" onClick={onBack}>返回</Button>}>
    <div className="cinema-section">
      <p className="cinema-article-byline">{plugin.meta.name}</p>
      <Notice error={list.error || list.warning}/>
      {list.busy && !list.page ? <div className="hpp-skeleton" role="status" aria-label="正在加载分区"/> : <MediaCards pluginId={plugin.meta.id} items={list.page?.items || []} open={item => open(plugin.meta.id, item.id, item)}/>}
      {list.page && !list.page.items.length && !list.busy && !list.error && <p className="cinema-content-state">这个分区暂无作品。</p>}
      {list.error && <Button size="sm" disabled={list.busy} onClick={list.retry}>重试分区</Button>}
      {list.page && <PageLoadMore next={list.page.next} busy={list.busy} error={list.error} more={list.more}/>}
    </div>
  </BrowseFrame>;
}
