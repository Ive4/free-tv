import { useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { IconButton } from "../components/ui";
import { IClose, IGrid, ISearch, ISource } from "../icons";
import { registerBackHandler } from "../back";
import type { InstalledPlugin } from "./client";
import { groupPlugins } from "./sourceGroups";
import SourceStrip from "./SourceStrip";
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
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [groupKey, setGroupKey] = useState("");
  const [overviewOpen, setOverviewOpen] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const overview = useRef<HTMLDialogElement>(null);
  const overviewList = useRef<HTMLDivElement>(null);
  const filtersId = useId();
  const overviewId = useId();
  const term = query.trim().toLocaleLowerCase();
  const items = useMemo(() => plugins
    .filter(plugin => !term || plugin.meta.name.toLocaleLowerCase().includes(term))
    .map(sourceItem), [plugins, term]);
  const groups = useMemo(() => {
    const listed = groupPlugins(plugins).filter(group => group.address);
    const standalone = plugins.filter(plugin => !plugin.origin?.manifest);
    return [
      { key: "", name: "全部", plugins },
      ...listed,
      ...(standalone.length ? [{ key: "standalone", name: "单独导入", plugins: standalone }] : []),
    ];
  }, [plugins]);
  const activeGroup = groups.find(group => group.key === groupKey) ?? groups[0];

  useLayoutEffect(() => {
    if (!overviewOpen) return;
    const dialog = overview.current!;
    dialog.showModal();
    const unregister = registerBackHandler(() => { closeOverview(); return true; });
    return () => { unregister(); dialog.close(); };
  }, [overviewOpen]);

  function closeOverview(animate = false) {
    overview.current!.toggleAttribute("data-motion", animate);
    setOverviewOpen(false);
  }

  function close() {
    setOpen(false);
    setQuery("");
    trigger.current?.focus({ preventScroll: true });
  }

  function select(id: string, selection: "direct" | "page") {
    onSelect(id);
    if (open && selection === "direct") close();
  }

  return <div className="category-source-picker" onKeyDown={event => {
    if (open && !overviewOpen && event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      close();
    }
  }}>
    <IconButton size="sm" aria-label="展开全部片源" title="展开全部片源" disabled={!plugins.length}
      aria-haspopup="dialog" aria-expanded={overviewOpen} aria-controls={overviewId}
      className="source-strip-control category-source-expand" onClick={event => {
        overview.current!.toggleAttribute("data-motion", event.detail > 0);
        setGroupKey("");
        setOverviewOpen(true);
      }}>
      <IGrid size={18}/>
    </IconButton>
    <IconButton size="sm" ref={trigger} aria-label="找片源" title="找片源" aria-expanded={open} aria-controls={filtersId}
      className="source-strip-control category-source-find" onClick={() => open ? close() : setOpen(true)}>
      <ISearch size={18}/>
    </IconButton>
    <div id={filtersId} hidden={!open} className="category-source-filters">
      {open && <>
        <GlassInput size="sm" className="category-source-search" type="search" aria-label="搜索片源名称" placeholder="搜索片源名称" value={query} autoFocus
          onValueChange={setQuery} onClear={() => setQuery("")}
          onKeyDown={event => {
            if (event.key === "Enter" && !event.nativeEvent.isComposing && items.length === 1) {
              event.preventDefault();
              select(items[0].id, "direct");
            }
          }}/>
      </>}
    </div>
    <SourceStrip items={items} selectedId={selectedId} label="分类片源" filter={term} onSelect={select}/>
    <dialog ref={overview} id={overviewId} className="category-source-overview"
      aria-labelledby={overviewId + "-title"}
      onCancel={event => { event.preventDefault(); closeOverview(); }}
      onClick={event => { if (event.target === event.currentTarget) closeOverview(event.detail > 0); }}>
      <GlassCard as="div" blur={12} tint={theme === "dark" ? 0.8 : 0.9} optics={FREETV_DIALOG_OPTICS} className="category-overview-frame">
        <header className="category-overview-header">
          <h2 id={overviewId + "-title"}>全部片源</h2>
          <span aria-live="polite">{activeGroup.plugins.length} 个</span>
          <IconButton size="sm" aria-label="关闭全部片源" className="source-strip-control"
            onClick={event => closeOverview(event.detail > 0)}><IClose size={18}/></IconButton>
        </header>
        <div className="category-overview-body">
          <nav className="category-overview-groups" aria-label="片源分组">
            {groups.map(group => <button type="button" className="category-overview-group" key={group.key}
              aria-pressed={group.key === activeGroup.key} title={group.name} onClick={() => {
                setGroupKey(group.key);
                overviewList.current!.scrollTop = 0;
              }}>{group.name}</button>)}
          </nav>
          <div className="category-overview-list" ref={overviewList}>
            {activeGroup.plugins.length ? <div className="category-overview-grid">
              {activeGroup.plugins.map(plugin => {
                const { id, label, icon } = sourceItem(plugin);
                return <button type="button" className="category-overview-choice" key={id} title={label}
                  aria-pressed={id === selectedId} onClick={event => { closeOverview(event.detail > 0); select(id, "direct"); }}>
                  <span className="source-strip-glyph" aria-hidden="true">{icon}</span>
                  <span className="source-strip-name">{label}</span>
                </button>;
              })}
            </div> : <p className="hpp-muted">暂无可选片源</p>}
          </div>
        </div>
      </GlassCard>
    </dialog>
  </div>;
}
