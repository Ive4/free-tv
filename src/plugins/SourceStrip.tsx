import { useCallback, useId, useLayoutEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { IconButton } from "../components/ui";
import { GlassButton } from "../components/liquid-glass/glass-button";
import { IBack, IChevR } from "../icons";
import { isMobile } from "../environment";

interface SourceItem {
  id: string;
  label: string;
  icon?: ReactNode;
  detail?: string;
}

function centerSource(strip: HTMLElement, button: HTMLButtonElement) {
  strip.scrollLeft = button.offsetLeft + (button.offsetWidth - strip.clientWidth) / 2;
}

export default function SourceStrip({ items, selectedId, label, filter = "", onSelect }: {
  items: SourceItem[];
  selectedId: string;
  label: string;
  filter?: string;
  onSelect: (id: string, selection: "direct" | "page") => void;
}) {
  const [focusedId, setFocusedId] = useState("");
  const bar = useRef<HTMLDivElement>(null);
  const strip = useRef<HTMLElement>(null);
  const previous = useRef<HTMLButtonElement>(null);
  const next = useRef<HTMLButtonElement>(null);
  const pageStarts = useRef([0]);
  const pagedSelection = useRef<string | null>(null);
  const lastFilter = useRef(filter);
  const stripId = useId();
  const order = items.map(item => item.id).join("\0");
  const tabStop = items.find(item => item.id === focusedId)
    ?? items.find(item => item.id === selectedId) ?? items[0];

  const updateEdges = useCallback(() => {
    const el = strip.current!;
    previous.current!.disabled = el.scrollLeft <= 1;
    next.current!.disabled = el.scrollLeft >= el.scrollWidth - el.clientWidth - 1;
  }, []);

  const measurePages = useCallback(() => {
    const el = strip.current!;
    const row = bar.current!;
    row.dataset.overflow = String(el.scrollWidth > row.clientWidth + 1);

    const end = el.scrollWidth - el.clientWidth;
    const buttons = el.querySelectorAll("button");
    const inset = buttons[0]?.offsetLeft ?? 0;
    const stops = [0];
    for (const button of buttons) {
      const start = stops[stops.length - 1];
      if (button.offsetLeft + button.offsetWidth <= start + el.clientWidth - inset + 1) continue;
      const position = Math.min(end, button.offsetLeft - inset);
      if (position > start + 1) stops.push(position);
      if (position === end) break;
    }
    if (end > stops[stops.length - 1] + 1) stops.push(end);
    pageStarts.current = stops;
    updateEdges();
  }, [updateEdges]);

  useLayoutEffect(measurePages, [items, measurePages]);
  useLayoutEffect(() => {
    if (lastFilter.current !== filter) {
      lastFilter.current = filter;
      pagedSelection.current = null;
      setFocusedId("");
    }
    const el = strip.current!;
    const active = el.querySelector<HTMLButtonElement>('[aria-pressed="true"]');
    const keepPage = pagedSelection.current === selectedId && active
      && active.offsetLeft >= el.scrollLeft - 1
      && active.offsetLeft + active.offsetWidth <= el.scrollLeft + el.clientWidth + 1;
    if (!keepPage) {
      if (filter) el.scrollLeft = 0;
      else if (active) centerSource(el, active);
    }
    updateEdges();
  }, [order, selectedId, filter, updateEdges]);

  useLayoutEffect(() => {
    const el = strip.current!;
    const observer = new ResizeObserver(measurePages);
    observer.observe(bar.current!);
    function wheel(event: WheelEvent) {
      if (event.ctrlKey || Math.abs(event.deltaX) >= Math.abs(event.deltaY)) return;
      if (event.deltaY < 0 ? previous.current!.disabled : next.current!.disabled) return;
      event.preventDefault();
      el.scrollLeft += event.deltaY * (event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? el.clientWidth : 1);
    }
    if (!isMobile) el.addEventListener("wheel", wheel, { passive: false });
    return () => {
      observer.disconnect();
      el.removeEventListener("wheel", wheel);
    };
  }, [measurePages]);

  function pick(id: string, button: HTMLButtonElement) {
    pagedSelection.current = null;
    setFocusedId(id);
    centerSource(strip.current!, button);
    updateEdges();
    onSelect(id, "direct");
  }

  function turnPage(direction: -1 | 1) {
    const el = strip.current!;
    const stops = direction === 1 ? pageStarts.current : pageStarts.current.slice().reverse();
    const destination = stops.find(start => direction * (start - el.scrollLeft) > 1);
    if (destination === undefined) return;
    el.scrollLeft = destination;

    const viewport = el.getBoundingClientRect();
    const center = (viewport.left + viewport.right) / 2;
    let distance = Infinity;
    let middle: SourceItem | undefined;
    for (const [index, button] of el.querySelectorAll("button").entries()) {
      const chip = button.getBoundingClientRect();
      if (chip.left < viewport.left - 1 || chip.right > viewport.right + 1) continue;
      const gap = Math.abs((chip.left + chip.right) / 2 - center);
      if (gap < distance) {
        distance = gap;
        middle = items[index];
      }
    }
    if (middle) {
      pagedSelection.current = middle.id;
      setFocusedId(middle.id);
      onSelect(middle.id, "page");
    }
    updateEdges();
  }

  function moveFocus(event: KeyboardEvent<HTMLButtonElement>, index: number) {
    switch (event.key) {
      case "ArrowLeft": index -= 1; break;
      case "ArrowRight": index += 1; break;
      case "Home": index = 0; break;
      case "End": index = items.length - 1; break;
      default: return;
    }
    event.preventDefault();
    strip.current!.querySelectorAll("button")[index]?.focus();
  }

  return <div className="source-strip-bar" ref={bar}>
    <IconButton size="sm" ref={previous} className="source-strip-control source-strip-arrow"
      aria-label="上一页片源" title="上一页片源" aria-controls={stripId} onClick={() => turnPage(-1)}><IBack size={16}/></IconButton>
    <nav id={stripId} ref={strip} className="hpp-provider-tabs source-strip-tabs" aria-label={label} onScroll={updateEdges}>
      {filter && !items.length && <p className="hpp-muted" role="status">没有符合条件的片源。</p>}
      {items.map((item, index) => <GlassButton material="clear" size="sm" pull={false} type="button" key={item.id} title={item.label}
        aria-pressed={selectedId === item.id} tabIndex={tabStop === item ? 0 : -1}
        onFocus={() => setFocusedId(item.id)} onKeyDown={event => moveFocus(event, index)}
        onClick={event => pick(item.id, event.currentTarget as HTMLButtonElement)}>
        {item.icon && <span className="source-strip-glyph" aria-hidden="true">{item.icon}</span>}
        <span className="source-strip-name">{item.label}</span>
        {item.detail && <span className="source-strip-detail">{item.detail}</span>}
      </GlassButton>)}
    </nav>
    <IconButton size="sm" ref={next} className="source-strip-control source-strip-arrow"
      aria-label="下一页片源" title="下一页片源" aria-controls={stripId} onClick={() => turnPage(1)}><IChevR size={16}/></IconButton>
  </div>;
}
