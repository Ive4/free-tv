import type { SmartAction } from "./intent";
import type { ImportPreview } from "../plugins/PluginDistribution";

export type TvDirection = "up" | "down" | "left" | "right";
export type TvAction = Extract<SmartAction, { kind: "search" | "resumeHistory" }> | PlaybackAction
  | { kind: "move"; direction: TvDirection }
  | { kind: "confirm" | "back" }
  | { kind: "fill"; field: string; value: string; public: boolean }
  | { kind: "prepareImport"; locations: string[]; public: boolean }
  | { kind: "reviewPlugins"; preview: ImportPreview };

export type PlaybackAction = Exclude<SmartAction, { kind: "search" | "resumeHistory" | "episode" | "setRate" }>
  | (Extract<SmartAction, { kind: "episode" | "setRate" }> & { playback?: string })
  | { kind: "selectEpisode"; playback: string; index: number }
  | { kind: "loadEpisodes"; playback: string };
export type PlaybackHandler = (action: PlaybackAction) => string | Promise<string>;

export type RemoteEpisode = { index: number; label: string; locked: boolean };
export type RemotePlayback = {
  id: string;
  title: string;
  episodeLabel: string;
  currentIndex?: number;
  previous: boolean;
  next: boolean;
  selectable: boolean;
  more: boolean;
  rate?: number;
  episodes: RemoteEpisode[];
};

let playback: { execute: PlaybackHandler; read: () => RemotePlayback | null } | undefined;
export function registerRemotePlayback(execute: PlaybackHandler, read: () => RemotePlayback | null) {
  const registration = { execute, read };
  playback = registration;
  return () => { if (playback === registration) playback = undefined; };
}

export function currentRemotePlayback() {
  if (document.querySelector("[data-tv-modal][data-tv-local]")) return null;
  return playback?.read() ?? null;
}

export function remotePlayback(action: PlaybackAction) {
  if ("playback" in action && action.playback && currentRemotePlayback()?.id !== action.playback) {
    return "电视正在播放的内容已变化，请重新选择。";
  }
  return playback?.execute(action) ?? "电视当前没有可操作的播放器。";
}

export const tvTextInputs = "textarea, input:not([type]), input:is([type=text], [type=search], [type=url], [type=email], [type=password], [type=number], [type=tel])";

type TextField = HTMLInputElement | HTMLTextAreaElement;
let focusedField: { id: string; element: TextField; appOnly: boolean } | undefined;

function requiresApp(element: TextField) {
  return element.type === "password" || element.autocomplete === "one-time-code" ||
    element.closest("[data-tv-fill-private]") !== null;
}

export function focusRemoteField(element: EventTarget) {
  if ((element instanceof HTMLInputElement || element instanceof HTMLTextAreaElement) && element.matches(tvTextInputs)) {
    focusedField = { id: crypto.randomUUID(), element, appOnly: requiresApp(element) };
  }
}

export function blurRemoteField(element: EventTarget) {
  if (focusedField?.element === element) focusedField = undefined;
}

export function activeRemoteField() {
  const field = focusedField;
  if (!field) return undefined;
  const { element } = field;
  if (element !== document.activeElement || !element.matches(tvTextInputs) ||
      element.readOnly || element.matches(":disabled") || !element.getClientRects().length ||
      getComputedStyle(element).visibility !== "visible" ||
      element.closest("[hidden], [inert], [aria-hidden=true], [data-tv-fill-blocked]") ||
      document.querySelector("[data-tv-modal][data-tv-local]")) return undefined;

  const appOnly = requiresApp(element);
  if (field.appOnly !== appOnly) {
    field.id = crypto.randomUUID();
    field.appOnly = appOnly;
  }
  const label = element.getAttribute("aria-label")?.trim() || element.labels?.[0]?.textContent?.trim() ||
    element.placeholder.trim() || "输入框";
  return { id: field.id, label, appOnly, element };
}

export function remoteFill(fieldId: string, value: string) {
  const target = activeRemoteField();
  if (!target || target.id !== fieldId) return "电视目标已变化，草稿已保留。";
  const { element } = target;
  if (element.maxLength >= 0 && value.length > element.maxLength) return "文字超过电视输入框的长度上限。";
  const prototype = element instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  const setValue = Object.getOwnPropertyDescriptor(prototype, "value")!.set!;
  const previous = element.value;
  setValue.call(element, value);
  if (element.type === "number" && value !== "" && element.value === "") {
    setValue.call(element, previous);
    return "电视当前需要填写数字。";
  }
  element.dispatchEvent(new Event("input", { bubbles: true }));
  return `已填入电视「${target.label}」。`;
}

export type TvViewing = { id: string; suspend: () => Promise<void> };
let viewing: TvViewing | null = null;

export function registerTvViewing(view: TvViewing) {
  viewing = view;
  return () => { if (viewing === view) viewing = null; };
}

export function readTvViewing() {
  return viewing;
}
