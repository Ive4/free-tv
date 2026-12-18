import { useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { Button, IconButton } from "../components/ui";
import { IBack, IChevR, IClose, ISearch, ISource } from "../icons";
import { registerBackHandler } from "../back";
import type { InstalledPlugin } from "./client";
import { groupPlugins } from "./sourceGroups";
import { GlassCard } from "../components/liquid-glass/glass-card";
import { GlassInput } from "../components/liquid-glass/glass-input";
import { FREETV_DIALOG_OPTICS, useGlassPreferences } from "../components/liquidGlassSupport";

function sourceItem(plugin: InstalledPlugin) {
  return {
    id: plugin.meta.id,
    label: plugin.meta.name,
    icon: <ISource size={16}/>,
  };
}

export default function CategorySourcePicker({ plugins, selectedId, onSelect }: {
  plugins: InstalledPlugin[];
  selectedId: string;
  onSelect: (id: string) => void;
}) {
  const { theme } = useGlassPreferences();
  const [searchOpen, setSearchOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [groupKey, setGroupKey] = useState("");
  const [overviewOpen, setOverviewOpen] = useState(false);
  const [visibleLimit, setVisibleLimit] = useState(60);
  const searchTrigger = useRef<HTMLButtonElement>(null);
  const overview = useRef<HTMLDialogElement>(null);
  const overviewList = useRef<HTMLDivElement>(null);
  const searchOpenRef = useRef(false);
  searchOpenRef.current = searchOpen;
  const searchId = useId();
  const overviewId = useId();
  const term = query.trim().toLocaleLowerCase();
  const currentIndex = useMemo(() => {
    if (!plugins.length) return -1;
    const index = plugins.findIndex(plugin => plugin.meta.id === selectedId);
    return index >= 0 ? index : 0;
  }, [plugins, selectedId]);
  const current = currentIndex >= 0 ? plugins[currentIndex] : undefined;
  const hasPrevious = currentIndex > 0;
  const hasNext = currentIndex >= 0 && currentIndex < plugins.length - 1;
  const groups = useMemo(() => {
    const listed = groupPlugins(plugins).filter(group => group.address);
    const standalone = plugins.filter(plugin => !plugin.origin?.manifest && !plugin.origin?.collection);
    return [
      { key: "", name: "全部", plugins },
      ...listed,
      ...(standalone.length ? [{ key: "standalone", name: "单独导入", plugins: standalone }] : []),
    ];
  }, [plugins]);
  const activeGroup = groups.find(group => group.key === groupKey) ?? groups[0];
  const visiblePlugins = useMemo(() => (searchOpen && term)
    ? activeGroup.plugins.filter(plugin => plugin.meta.name.toLocaleLowerCase().includes(term))
    : activeGroup.plugins, [activeGroup, searchOpen, term]);

  function closeSearch(restoreFocus = false) {
    setSearchOpen(false);
    setQuery("");
    if (restoreFocus) searchTrigger.current?.focus({ preventScroll: true });
  }

  useLayoutEffect(() => {
    if (!overviewOpen) return;
    const dialog = overview.current!;
    dialog.showModal();
    const unregister = registerBackHandler(() => {
      if (searchOpenRef.current) closeSearch(true);
      else closeOverview();
      return true;
    });
    return () => { unregister(); dialog.close(); };
  }, [overviewOpen]);

  function openOverview(animate: boolean) {
    overview.current!.toggleAttribute("data-motion", animate);
    setGroupKey("");
    setSearchOpen(false);
    setQuery("");
    setVisibleLimit(60);
    setOverviewOpen(true);
  }

  function closeOverview(animate = false) {
    overview.current!.toggleAttribute("data-motion", animate);
    setSearchOpen(false);
    setQuery("");
    setOverviewOpen(false);
  }

  function select(id: string) {
    onSelect(id);
  }

  return <section className="category-source-picker" aria-label="分类片源">
    <div className="category-source-switcher" role="group" aria-label="切换分类">
      <IconButton size="sm" className="source-strip-control category-source-prev"
        aria-label="上一个片源" title="上一个片源" disabled={!hasPrevious}
        onClick={() => hasPrevious && select(plugins[currentIndex - 1].meta.id)}>
        <IBack size={16}/>
      </IconButton>
      <button type="button" className="category-source-current"
        aria-label={current ? `当前片源：${current.meta.name}，点击展开全部片源` : "暂无片源"}
        title={current?.meta.name}
        aria-haspopup="dialog" aria-expanded={overviewOpen} aria-controls={overviewId}
        disabled={!current}
        onClick={event => openOverview(event.detail > 0)}>
        <span className="source-strip-glyph" aria-hidden="true"><ISource size={15}/></span>
        <span className="category-source-name">{current?.meta.name ?? "暂无片源"}</span>
      </button>
      <IconButton size="sm" className="source-strip-control category-source-next"
        aria-label="下一个片源" title="下一个片源" disabled={!hasNext}
        onClick={() => hasNext && select(plugins[currentIndex + 1].meta.id)}>
        <IChevR size={16}/>
      </IconButton>
    </div>
    <dialog ref={overview} id={overviewId} className="category-source-overview"
      aria-labelledby={overviewId + "-title"}
      onCancel={event => { event.preventDefault(); closeOverview(); }}
      onClick={event => { if (event.target === event.currentTarget) closeOverview(event.detail > 0); }}>
      <GlassCard as="div" blur={12} tint={theme === "dark" ? 0.8 : 0.9} optics={FREETV_DIALOG_OPTICS} className="category-overview-frame">
        <header className="category-overview-header">
          <h2 id={overviewId + "-title"}>全部片源</h2>
          <span aria-live="polite">{visiblePlugins.length} 个</span>
          <div className="category-overview-actions">
            <IconButton size="sm" ref={searchTrigger} aria-label="搜索片源" title="搜索片源"
              aria-pressed={searchOpen} aria-expanded={searchOpen} aria-controls={searchId}
              className="source-strip-control category-overview-find"
              onClick={() => searchOpen ? closeSearch(false) : setSearchOpen(true)}>
              <ISearch size={18}/>
            </IconButton>
            <IconButton size="sm" aria-label="关闭全部片源" className="source-strip-control"
              onClick={event => closeOverview(event.detail > 0)}><IClose size={18}/></IconButton>
          </div>
        </header>
        {searchOpen && <div id={searchId} className="category-overview-search" onKeyDown={event => {
          if (event.key === "Escape") {
            event.preventDefault();
            event.stopPropagation();
            closeSearch(true);
          }
        }}>
          <GlassInput size="sm" className="category-source-search" type="search" aria-label="搜索片源名称" placeholder="搜索片源名称" value={query} autoFocus
            onValueChange={setQuery} onClear={() => setQuery("")}
            onKeyDown={event => {
              if (event.key === "Enter" && !event.nativeEvent.isComposing && visiblePlugins.length === 1) {
                event.preventDefault();
                closeOverview(false);
                select(visiblePlugins[0].meta.id);
              }
            }}/>
        </div>}
        <div className="category-overview-body">
          <nav className="category-overview-groups" aria-label="片源分组">
            {groups.map(group => <button type="button" className="category-overview-group" key={group.key}
              aria-pressed={group.key === activeGroup.key} title={group.name} onClick={() => {
                setGroupKey(group.key);
                setVisibleLimit(60);
                overviewList.current!.scrollTop = 0;
              }}>{group.name}</button>)}
          </nav>
          <div className="category-overview-list" ref={overviewList}>
            {visiblePlugins.length ? <><div className="category-overview-grid">
              {(searchOpen && term ? visiblePlugins : visiblePlugins.slice(0, visibleLimit)).map(plugin => {
                const { id, label, icon } = sourceItem(plugin);
                return <button type="button" className="category-overview-choice" key={id} title={label}
                  aria-pressed={id === selectedId} onClick={event => { closeOverview(event.detail > 0); select(id); }}>
                  <span className="source-strip-glyph" aria-hidden="true">{icon}</span>
                  <span className="source-strip-name">{label}</span>
                </button>;
              })}
            </div>{!(searchOpen && term) && visiblePlugins.length > visibleLimit && (
              <div className="mt-3 flex justify-center">
                <Button size="sm" onClick={() => setVisibleLimit(limit => limit + 60)}>显示更多（{visibleLimit} / {visiblePlugins.length}）</Button>
              </div>
            )}</> : <p className="hpp-muted">{searchOpen && term ? "没有符合条件的片源。" : "暂无可选片源"}</p>}
          </div>
        </div>
      </GlassCard>
    </dialog>
  </section>;
}
