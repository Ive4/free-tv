import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { IBell, IBellF, IClose, IStar, IStarF } from "../icons";
import CoverImage from "../components/CoverImage";
import { registerBackHandler } from "../back";
import { animateEntrance, dialogTransform, pointerMotion, UI_EASE_OUT } from "../motion";
import type { MediaDetail, MediaItem } from "./protocol";
import { detailCategoryChips, type DetailCategoryChip } from "./detailCategory";
import { Button, IconButton } from "../components/ui";
import { GlassButton } from "../components/liquid-glass/glass-button";
import { GlassCard } from "../components/liquid-glass/glass-card";
import { FREETV_DIALOG_OPTICS, useGlassPreferences } from "../components/liquidGlassSupport";

function animateDetailExit(dialog: HTMLDialogElement, duration: number, transform: string) {
  const bounds = dialog.getBoundingClientRect();
  const layer = document.createElement("div");
  layer.className = "hg-detail-exit";
  layer.inert = true;
  layer.setAttribute("aria-hidden", "true");

  // Keep a visual copy while the live dialog closes and releases focus immediately.
  const panel = document.createElement("div");
  panel.className = "hg-detail-sheet hg-detail-exit-panel";
  Object.assign(panel.style, {
    left: `${bounds.left}px`, top: `${bounds.top}px`,
    width: `${bounds.width}px`, height: `${bounds.height}px`,
  });
  panel.append(dialog.firstElementChild!.cloneNode(true));
  panel.querySelectorAll("canvas").forEach(canvas => canvas.remove());
  panel.querySelectorAll("[data-glass-ready]").forEach(el => el.removeAttribute("data-glass-ready"));
  panel.querySelectorAll("[id]").forEach(element => element.removeAttribute("id"));
  const scroll = dialog.querySelector(".hg-detail-scroll")!;
  const scrim = document.createElement("div");
  scrim.className = "hg-detail-exit-scrim";
  const opacity = getComputedStyle(dialog).opacity;
  const scrimOpacity = getComputedStyle(dialog, "::backdrop").opacity;
  layer.append(scrim, panel);
  dialog.closest(".win-root")!.append(layer);
  panel.querySelector(".hg-detail-scroll")!.scrollTop = scroll.scrollTop;

  const timing = { duration, easing: UI_EASE_OUT, fill: "both" } as const;
  const exit = panel.animate([{ opacity, transform: "none" }, { opacity: 0, transform }], timing);
  scrim.animate([{ opacity: scrimOpacity }, { opacity: 0 }], timing);
  exit.onfinish = () => layer.remove();
}

/** The same decision surface is used by discovery, search and the library. */
export default function MediaDetailSheet({ item, poster, posterPending, source, favorite, tracking, trackingBusy, loading = false, onFavorite, onTrack, onOpenCategory, onClose, error, onRetry, children }: {
  item: MediaDetail | MediaItem | null; poster?: string; posterPending?: boolean; source: string; favorite: boolean;
  tracking: boolean; trackingBusy?: boolean; loading?: boolean; onFavorite: () => void; onTrack: () => void; onOpenCategory?: (chip: DetailCategoryChip) => void; onClose: () => void;
  error: string; onRetry: () => void; children: ReactNode;
}) {
  const categoryChips = detailCategoryChips(item);
  const { theme } = useGlassPreferences();
  const ref = useRef<HTMLDialogElement>(null), close = useRef(onClose);
  close.current = onClose;
  const [expanded, setExpanded] = useState(false);
  useLayoutEffect(() => {
    const dialog = ref.current!;
    dialog.closest(".win-root")?.querySelector(".hg-detail-exit")?.remove();
    dialog.showModal();
    const unregister = registerBackHandler(() => { close.current(); return true; });
    let entrance: Animation | undefined;
    const preset = pointerMotion(dialog);
    if (preset) {
      dialog.dataset.motion = "enter";
      entrance = animateEntrance(dialog, { preset, effect: "dialog" });
    }
    return () => {
      delete dialog.dataset.motion;
      entrance?.cancel();
      unregister();
      dialog.close();
    };
  }, []);
  const dismiss = (pointer: boolean) => {
    const dialog = ref.current!;
    const preset = pointer && pointerMotion(dialog);
    if (preset) animateDetailExit(dialog, preset.dialogExit, dialogTransform(preset));
    onClose();
  };
  return <dialog ref={ref} data-theme={theme} className="hg-detail-sheet" aria-labelledby="hg-detail-title"
    onCancel={e => { e.preventDefault(); onClose(); }} onClick={e => { if (e.target === e.currentTarget) dismiss(e.detail > 0); }}>
    <GlassCard as="div" blur={12} tint={theme === "dark" ? 0.78 : 0.88} optics={FREETV_DIALOG_OPTICS} className="hg-detail-frame">
      <div className="hg-sheet-handle"/>
      <header className="hg-detail-heading"><h2 id="hg-detail-title">作品详情</h2><div>
        <IconButton size="sm" aria-label={favorite ? "取消本地收藏" : "本地收藏"} title={favorite ? "取消本地收藏" : "本地收藏"} aria-pressed={favorite} onClick={onFavorite} disabled={!item}>
          {favorite ? <IStarF size={20}/> : <IStar size={20}/>}
        </IconButton>
        <IconButton size="sm" aria-label={tracking ? "取消追更" : "追更这部作品"} title={tracking ? "已追更" : "追更这部作品"} aria-pressed={tracking} loading={trackingBusy} onClick={onTrack} disabled={!item}>
          {tracking ? <IBellF size={20}/> : <IBell size={20}/>}
        </IconButton>
        <IconButton size="sm" aria-label="关闭详情" onClick={e => dismiss(e.detail > 0)} autoFocus>
          <IClose size={20}/>
        </IconButton>
      </div></header>
      <div className="hg-detail-scroll">
        <div className="hg-detail-hero"><div className="hg-detail-cover"><CoverImage src={poster} pending={posterPending}/></div>
          <div className="min-w-0 flex-1"><h1>{item?.title || (loading ? "正在读取作品…" : "作品详情")}</h1><p>{[item?.year,
            item?.totalEpisodes !== undefined ? `共 ${item.totalEpisodes} 集` : undefined,
            item?.episodeCount !== undefined && item.episodeCount !== item.totalEpisodes ? `已更新 ${item.episodeCount} 集` : undefined,
            item?.episodeCount === undefined && item?.totalEpisodes === undefined ? item?.badge : undefined, source].filter(Boolean).join(" · ")}</p>
            {!item && loading && <div className="hg-detail-skeleton-meta" aria-hidden="true"><span className="shimmer"/><span className="shimmer"/></div>}
            {item?.score !== undefined && <strong className="hg-detail-score"><IStarF size={17}/> {item.score.toFixed(1)} <small>分</small></strong>}
            {categoryChips.length > 0 && <div className="hg-detail-tags" aria-label="作品分类">{categoryChips.map(chip => onOpenCategory
              ? <button type="button" key={chip.key} className="hg-detail-tag" aria-label={`进入分类 ${chip.label}`} onClick={() => onOpenCategory(chip)}>{chip.label}</button>
              : <span key={chip.key}>{chip.label}</span>)}</div>}
          </div>
        </div>
        <div className="hg-synopsis">
          {!item?.description && loading
            ? <div className="hg-detail-skeleton-lines" role="status" aria-label="正在读取简介"><span className="shimmer"/><span className="shimmer"/><span className="shimmer is-short"/></div>
            : <><p className={expanded ? "" : "is-clamped"}>{item?.description || "暂无简介"}</p>{!!item?.description && item.description.length > 80 && <GlassButton material="clear" size="sm" aria-expanded={expanded} onClick={() => setExpanded(v => !v)}>{expanded ? "收起" : "展开"}</GlassButton>}</>}
        </div>
        {error && <div role="alert" className="hg-detail-error"><p>{error}</p><Button size="sm" onClick={onRetry}>重试</Button></div>}
        {children}
      </div>
    </GlassCard>
  </dialog>;
}
