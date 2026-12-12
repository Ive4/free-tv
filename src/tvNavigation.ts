import { useEffect, useRef, type RefObject } from "react";
import { registerBackHandler } from "./back";
import { tvTextInputs, type TvDirection } from "./remote/tvActions";

const controls = "button, a[href], summary, input:not([type=hidden]), select, textarea, [tabindex='0']";
const modals = "dialog[open], [role=dialog][aria-modal=true], [data-tv-modal]";
const directions: Readonly<Record<string, readonly [boolean, number]>> = {
  ArrowLeft: [true, -1], ArrowRight: [true, 1],
  ArrowUp: [false, -1], ArrowDown: [false, 1],
};

export function isSelectPickerOpen(target: EventTarget | null) {
  return target instanceof Element && CSS.supports("selector(select:open)") && target.closest("select:open") !== null;
}

function visible(element: HTMLElement) {
  for (let details = element.closest("details:not([open])"); details; details = details.parentElement?.closest("details:not([open])") ?? null) {
    if (!details.querySelector(":scope > summary")?.contains(element)) return false;
  }
  return !element.closest("[hidden], [inert], [aria-hidden=true]") &&
    element.getClientRects().length > 0 && getComputedStyle(element).visibility === "visible";
}

function focusable(element: Element | null): element is HTMLElement {
  return element instanceof HTMLElement && element.matches(controls) &&
    !element.matches(":disabled, [aria-disabled=true]") && visible(element);
}

function verticalScrollContainer(element: HTMLElement, boundary: HTMLElement) {
  for (let current = element.parentElement; current && current !== boundary; current = current.parentElement) {
    const overflowY = getComputedStyle(current).overflowY;
    if ((overflowY === "auto" || overflowY === "scroll") && current.scrollHeight > current.clientHeight + 1) return current;
  }
  return null;
}

function pickCandidate(
  origin: DOMRect,
  from: HTMLElement,
  candidates: Iterable<Element>,
  [horizontal, sign]: readonly [boolean, number],
) {
  const primary = horizontal ? "left" : "top", end = horizontal ? "right" : "bottom";
  const cross = horizontal ? "top" : "left", crossEnd = horizontal ? "bottom" : "right";
  let best: HTMLElement | undefined, bestScore = Infinity;
  for (const candidate of candidates) {
    if (candidate === from || !focusable(candidate)) continue;
    const box = candidate.getBoundingClientRect();
    if ((box[primary] + box[end] - origin[primary] - origin[end]) * sign <= 1) continue;
    const gap = Math.max(0, sign > 0 ? box[primary] - origin[end] : origin[primary] - box[end]);
    const crossGap = Math.max(0, origin[cross] - box[crossEnd], box[cross] - origin[crossEnd]);
    const offset = Math.abs(box[cross] + box[crossEnd] - origin[cross] - origin[crossEnd]) / 2;
    const score = gap + 3 * crossGap + offset * .25;
    if (score < bestScore) { best = candidate; bestScore = score; }
  }
  return best;
}

function nextControl(scope: HTMLElement, from: HTMLElement, direction: readonly [boolean, number]) {
  const [horizontal, sign] = direction;
  const origin = from.getBoundingClientRect();
  const fromScroller = verticalScrollContainer(from, scope);
  if (!horizontal && fromScroller) {
    const inside = pickCandidate(origin, from, fromScroller.querySelectorAll(controls), direction);
    if (inside) return inside;
  }
  const visibleOutside = [...scope.querySelectorAll(controls)].filter(candidate => {
    if (horizontal) return true;
    const candidateScroller = verticalScrollContainer(candidate as HTMLElement, scope);
    if (!candidateScroller || candidateScroller === fromScroller) return true;
    const scrollerRect = candidateScroller.getBoundingClientRect();
    const box = candidate.getBoundingClientRect();
    return sign < 0 ? box.top < scrollerRect.bottom - 1 : box.bottom > scrollerRect.top + 1;
  });
  return pickCandidate(origin, from, visibleOutside, direction);
}

export function useTvNavigation(root: RefObject<HTMLDivElement | null>, enabled: boolean, keyboardNavigation: boolean) {
  const remote = useRef<(direction: TvDirection | "confirm") => string>(() => "电视焦点不可用。");
  useEffect(() => {
    const app = root.current;
    if (!enabled || !app) return;
    let scope: HTMLElement = app;
    const focusHistory = new WeakMap<HTMLElement, HTMLElement>();
    let adjusting: HTMLInputElement | undefined;
    let stopAdjusting: (() => void) | undefined;
    let pendingText: { target: HTMLElement; inputMode: string | null } | undefined;
    const restoreInputMode = () => {
      if (!pendingText) return;
      const { target, inputMode } = pendingText;
      if (inputMode === null) target.removeAttribute("inputmode");
      else target.setAttribute("inputmode", inputMode);
      pendingText = undefined;
    };
    const focusControl = (target: HTMLElement) => {
      restoreInputMode();
      if (keyboardNavigation && target.matches(tvTextInputs)) {
        pendingText = { target, inputMode: target.getAttribute("inputmode") };
        target.setAttribute("inputmode", "none");
      }
      target.focus({ preventScroll: true });
      if (document.activeElement !== target) {
        restoreInputMode();
        return false;
      }
      target.scrollIntoView({ block: "nearest", inline: "nearest" });
      return true;
    };
    const endAdjustment = () => {
      adjusting?.removeAttribute("data-tv-adjusting");
      adjusting = undefined;
      stopAdjusting?.();
      stopAdjusting = undefined;
    };
    const modal = () => [...app.querySelectorAll<HTMLElement>(modals)].reverse().find(visible);
    const syncFocus = () => {
      scope = modal() ?? app.querySelector<HTMLElement>("[data-tv-scope]") ?? app;
      const current = document.activeElement;
      if (isSelectPickerOpen(current)) return;
      if (scope.contains(current) && focusable(current)) return current;
      const previous = focusHistory.get(scope);
      const preferred = [...scope.querySelectorAll("[data-tv-initial], [aria-current=page]")].find(focusable);
      const target = focusable(previous ?? null) ? previous : preferred ??
        [...scope.querySelectorAll(controls)].find(focusable);
      return target && focusControl(target) ? target : undefined;
    };
    const remember = (event: FocusEvent) => {
      if (event.target !== adjusting) endAdjustment();
      if (event.target !== pendingText?.target) restoreInputMode();
      const target = event.target instanceof Element ? event.target : null;
      if (focusable(target)) {
        const layer = target.closest<HTMLElement>(modals) ?? target.closest<HTMLElement>("[data-tv-scope]") ?? app;
        focusHistory.set(layer, target);
      }
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || event.altKey || event.ctrlKey || event.metaKey) return;
      const direction = directions[event.key];
      if (!direction && event.key !== "Enter") return;
      const target = syncFocus();
      if (!target) return;
      if (event.key === "Enter" && pendingText?.target === target) {
        event.preventDefault();
        if (event.repeat) return;
        restoreInputMode();
        // A new focus after confirmation opens the Android keyboard.
        target.blur();
        target.focus({ preventScroll: true });
        return;
      }
      if (target instanceof HTMLInputElement && target.type === "range") {
        if (event.key === "Enter") {
          event.preventDefault();
          if (event.repeat) return;
          if (adjusting) endAdjustment();
          else {
            adjusting = target;
            target.setAttribute("data-tv-adjusting", "");
            stopAdjusting = registerBackHandler(() => { endAdjustment(); return true; }, 100);
          }
          return;
        }
        if (adjusting === target && direction) {
          event.preventDefault();
          const value = target.valueAsNumber + direction[1] * Number(target.dataset.tvStep ?? (target.step || "1"));
          Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set?.call(target, String(value));
          target.dispatchEvent(new Event("input", { bubbles: true }));
          return;
        }
      }
      if (event.key === "Enter" && target.matches("input[type=checkbox], input[type=radio]")) {
        event.preventDefault();
        if (!event.repeat) target.click();
        return;
      }
      if (!direction) return;
      event.preventDefault();
      const next = nextControl(scope, target, direction);
      if (!next) return;
      focusControl(next);
    };
    remote.current = (direction) => {
      const target = syncFocus();
      if (!target) return "电视焦点不可用。";
      if (target.closest("[data-tv-local][data-tv-modal]")) return "请在电视上完成当前操作。";
      if (direction === "confirm" && target.closest("[data-tv-local], [data-tv-remote-confirm]")?.hasAttribute("data-tv-local")) return "请在电视上确认。";
      const key = direction === "confirm" ? "Enter" : "Arrow" + direction[0].toUpperCase() + direction.slice(1);
      const event = new KeyboardEvent("keydown", { key, cancelable: true });
      onKey(event);
      if (direction === "confirm" && !event.defaultPrevented) {
        if (!target.matches("button,a[href],summary")) return "请在电视上确认。";
        target.click();
      }
      return direction === "confirm" ? "已确认电视焦点。" : "已移动电视焦点。";
    };
    app.addEventListener("focusin", remember);
    const observer = new MutationObserver(() => {
      if (keyboardNavigation || app.dataset.input === "keyboard") syncFocus();
    });
    observer.observe(app, { subtree: true, childList: true, attributes: true,
      attributeFilter: ["hidden", "inert", "open", "disabled", "aria-hidden", "aria-disabled", "aria-modal", "data-tv-scope", "data-tv-modal", "data-input"] });
    if (keyboardNavigation) {
      window.addEventListener("keydown", onKey);
      syncFocus();
    }
    return () => {
      observer.disconnect();
      app.removeEventListener("focusin", remember);
      window.removeEventListener("keydown", onKey);
      endAdjustment();
      restoreInputMode();
      remote.current = () => "电视焦点不可用。";
    };
  }, [root, enabled, keyboardNavigation]);
  return remote;
}
