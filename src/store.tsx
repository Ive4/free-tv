import { createContext, useCallback, useContext, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { isAndroidTv, isMobile, platform } from "./environment";
import { isMotionLevel, type MotionLevel } from "./motion";
import type { HandoffStart } from "./remote/playbackHandoff";
import type { MediaItem } from "./plugins/protocol";
import type { SourceStart } from "./plugins/sourceMatching";
import type { RemoteImport } from "./plugins/PluginDistribution";
import type { CategoryLaunchTarget, SearchLaunchTarget } from "./plugins/detailCategory";
import { VIDEO_CATEGORY_TYPES, type VideoCategoryType } from "./plugins/categoryTaxonomy";
export type Tab = "home" | "category" | "search" | "profile";
export type Theme = "dark" | "light";
export const NAV_SIZES = {
  small: { label: "小" },
  medium: { label: "中" },
  large: { label: "大" },
} as const;
export type NavSize = keyof typeof NAV_SIZES;
export function isNavSize(value: unknown): value is NavSize {
  return typeof value === "string" && Object.prototype.hasOwnProperty.call(NAV_SIZES, value);
}
export type PageInput = { kind: "plugins"; focusId?: string; importResultId?: string; remoteImport?: RemoteImport } | { kind: "settings" } | { kind: "cacheSettings" } | { kind: "openMedia" } | { kind: "downloads" } | { kind: "remoteSmart" } | { kind: "remoteSearch"; query: string } | { kind: "media"; pluginId: string; mediaId: string; item?: MediaItem; start?: SourceStart | HandoffStart } | { kind: "live"; pluginId: string } | { kind: "articles"; pluginId: string } | { kind: "article"; pluginId: string; articleId: string } | { kind: "feed"; pluginId: string };
export type Page = PageInput & { key: string };
function read<T>(key: string, fallback: T): T { try { return JSON.parse(localStorage.getItem(key) || "null") ?? fallback; } catch { return fallback; } }
const MAX_CATEGORY_CHOICES = 200;
const VALID_VIDEO_TYPES = new Set<string>(VIDEO_CATEGORY_TYPES.map(t => t.id));
function readCategoryChoices(): Map<string, string> {
  const raw = read<unknown>("hpp.categoryChoices", null);
  const map = new Map<string, string>();
  if (raw && typeof raw === "object" && !Array.isArray(raw)) {
    for (const [pluginId, categoryId] of Object.entries(raw)) {
      if (pluginId && typeof categoryId === "string" && categoryId) {
        map.set(pluginId, categoryId);
      }
    }
  }
  while (map.size > MAX_CATEGORY_CHOICES) {
    const oldest = map.keys().next().value;
    if (oldest === undefined) break;
    map.delete(oldest);
  }
  return map;
}
function readTypeCategorySelection(): {
  activeType: VideoCategoryType;
  selectedSubTag: string;
  selectedPluginId: string;
} {
  const raw = read<unknown>("hpp.typeCategorySelection", null);
  if (raw && typeof raw === "object" && !Array.isArray(raw)) {
    const record = raw as Record<string, unknown>;
    const activeType = typeof record.activeType === "string" && VALID_VIDEO_TYPES.has(record.activeType)
      ? record.activeType as VideoCategoryType
      : "movie";
    const selectedSubTag = typeof record.selectedSubTag === "string" ? record.selectedSubTag : "";
    const selectedPluginId = typeof record.selectedPluginId === "string" ? record.selectedPluginId : "";
    return { activeType, selectedSubTag, selectedPluginId };
  }
  return { activeType: "movie", selectedSubTag: "", selectedPluginId: "" };
}
function useApplication() {
  const [theme, setTheme] = useState<Theme>(() => read<string>("hpp.theme", "dark") === "light" ? "light" : "dark");
  const [motionLevel, setMotionLevel] = useState<MotionLevel>(() => {
    const value = read<unknown>("hpp.motionLevel", null);
    return isMotionLevel(value) ? value : "medium";
  });
  const [navSize, setNavSize] = useState<NavSize>(() => {
    const value = read<unknown>("hpp.navSize", null);
    return isNavSize(value) ? value : "medium";
  });
  const [startPage, setStartPage] = useState<Tab>(() => { const value = read<string>("hpp.startPage", "home"); return ["home", "search", "category", "profile"].includes(value) ? value as Tab : "home"; });
  const [cardColumns, setCardColumns] = useState<number>(() => { const value = read<number>("hpp.cardColumns", 0); return [4, 5, 6, 7, 8].includes(value) ? value : 0; });
  const [desktopTvMode, setDesktopTvMode] = useState(() => !isMobile && read<boolean>("hpp.desktopTvMode", false) === true);
  const isTv = isAndroidTv;
  const [tab, setTabRaw] = useState<Tab>(startPage), [stack, setStack] = useState<Page[]>([]);
  const [categoryLaunch, setCategoryLaunch] = useState<CategoryLaunchTarget | null>(null);
  const [categoryPluginId, setCategoryPluginId] = useState<string>(() => {
    const value = read<unknown>("hpp.categoryPluginId", "");
    return typeof value === "string" ? value : "";
  });
  const categoryChoices = useRef<Map<string, string>>(null!);
  if (categoryChoices.current === null) {
    categoryChoices.current = readCategoryChoices();
  }
  const getCategoryChoice = useCallback((pluginId: string) => categoryChoices.current.get(pluginId), []);
  const setCategoryChoice = useCallback((pluginId: string, categoryId: string) => {
    if (!pluginId || !categoryId) return;
    const map = categoryChoices.current;
    map.delete(pluginId);
    map.set(pluginId, categoryId);
    while (map.size > MAX_CATEGORY_CHOICES) {
      const oldest = map.keys().next().value;
      if (oldest === undefined) break;
      map.delete(oldest);
    }
    try {
      localStorage.setItem("hpp.categoryChoices", JSON.stringify(Object.fromEntries(map)));
    } catch {
      setError("无法保存应用偏好");
    }
  }, []);
  const [typeCategorySelection, setTypeCategorySelection] = useState<{
    activeType: VideoCategoryType;
    selectedSubTag: string;
    selectedPluginId: string;
  }>(readTypeCategorySelection);
  const [searchLaunch, setSearchLaunch] = useState<SearchLaunchTarget | null>(null);
  const [muteOnStartup, setMuteOnStartup] = useState(() => read<boolean>("hpp.startMuted", false) === true);
  const [volume, setVolume] = useState(() => { const v = read("hpp.volume", 0.7); return typeof v === "number" && Number.isFinite(v) ? Math.min(1, Math.max(0, v)) : 0.7; });
  const [watching, setWatching] = useState(false);
  const [muted, setMuted] = useState(muteOnStartup);
  const [theater, setTheater] = useState(false), [fs, setFs] = useState(false), [clean, setClean] = useState(false);
  const [strictSecurity, setStrict] = useState(true), [strictSecurityReady, setSecurityReady] = useState(false), [securityPending, setPending] = useState(false);
  const [rememberWindow, updateRememberWindow] = useState<boolean | null>(null);
  const [windowPreferencePending, setWindowPreferencePending] = useState(false);
  const [error, setError] = useState("");
  useEffect(() => {
    document.documentElement.classList.toggle("theme-light", theme === "light");
    document.documentElement.classList.toggle("dark", theme === "dark");
    document.documentElement.dataset.theme = theme;
    document.documentElement.style.colorScheme = theme;
    try { localStorage.setItem("hpp.theme", JSON.stringify(theme)); localStorage.setItem("hpp.startMuted", JSON.stringify(muteOnStartup)); localStorage.setItem("hpp.volume", JSON.stringify(volume)); } catch { setError("无法保存应用偏好"); }
  }, [theme, muteOnStartup, volume]);
  useEffect(() => {
    if (platform === "harmony") void invoke("set_system_bars", { light: theme === "light" });
  }, [theme]);
  useEffect(() => {
    try {
      localStorage.setItem("hpp.startPage", JSON.stringify(startPage));
      localStorage.setItem("hpp.cardColumns", JSON.stringify(cardColumns));
      localStorage.setItem("hpp.motionLevel", JSON.stringify(motionLevel));
      localStorage.setItem("hpp.navSize", JSON.stringify(navSize));
      if (!isMobile) localStorage.setItem("hpp.desktopTvMode", JSON.stringify(desktopTvMode));
    }
    catch { setError("无法保存应用偏好"); }
  }, [startPage, cardColumns, motionLevel, navSize, desktopTvMode]);
  useEffect(() => {
    try {
      localStorage.setItem("hpp.categoryPluginId", JSON.stringify(categoryPluginId));
    } catch {
      setError("无法保存应用偏好");
    }
  }, [categoryPluginId]);
  useEffect(() => {
    try {
      localStorage.setItem("hpp.typeCategorySelection", JSON.stringify(typeCategorySelection));
    } catch {
      setError("无法保存应用偏好");
    }
  }, [typeCategorySelection]);
  useEffect(() => {
    void invoke<{ strict_security: boolean; remember_window: boolean }>("app_boot").then(v => {
      setStrict(v.strict_security);
      setSecurityReady(true);
      updateRememberWindow(v.remember_window);
    }).catch(() => setError("无法读取启动设置"));
  }, []);
  const setStrictSecurity = useCallback(async (strict: boolean) => { setPending(true); try { setStrict(await invoke<boolean>("security_set", { strict })); } finally { setPending(false); } }, []);
  const setRememberWindow = useCallback(async (remember: boolean) => {
    setWindowPreferencePending(true);
    try { updateRememberWindow(await invoke<boolean>("window_remember_set", { remember })); }
    finally { setWindowPreferencePending(false); }
  }, []);
  const setTab = useCallback((tab: Tab) => {
    setCategoryLaunch(null);
    setSearchLaunch(null);
    setTabRaw(tab);
    setStack([]);
  }, []);
  const openCategory = useCallback((target: CategoryLaunchTarget) => {
    setSearchLaunch(null);
    setCategoryLaunch(target);
    setTabRaw("category");
    setStack([]);
  }, []);
  const clearCategoryLaunch = useCallback(() => setCategoryLaunch(null), []);
  const openSearch = useCallback((query: string) => {
    setCategoryLaunch(null);
    setSearchLaunch({ query, nonce: crypto.randomUUID() });
    setTabRaw("search");
    setStack([]);
  }, []);
  const clearSearchLaunch = useCallback(() => setSearchLaunch(null), []);
  const openSettings = useCallback(() => setStack(pages => {
    const index = pages.findIndex(page => page.kind === "settings");
    if (index < 0) return [...pages, { kind: "settings", key: crypto.randomUUID() }];
    return index === pages.length - 1 ? pages : pages.slice(0, index + 1);
  }), []);
  const openPluginImport = useCallback((importResultId: string) => setStack(pages => {
    const top = pages[pages.length - 1];
    if (top?.kind === "plugins") return [...pages.slice(0, -1), { ...top, focusId: undefined, importResultId }];
    return [...pages, { kind: "plugins", key: crypto.randomUUID(), importResultId }];
  }), []);
  const push = useCallback((p: PageInput) => setStack(old => [...old, { ...p, key: crypto.randomUUID() }]), []);
  const replace = useCallback((p: PageInput) => setStack(old => [...old.slice(0, -1), { ...p, key: crypto.randomUUID() }]), []);
  const pop = useCallback(() => setStack(old => old.slice(0, -1)), []);
  return { watching, setWatching, platform, isTv, desktopTvMode, setDesktopTvMode, theme, setTheme, motionLevel, setMotionLevel, navSize, setNavSize, startPage, setStartPage, cardColumns, setCardColumns, tab, setTab, openCategory, categoryLaunch, clearCategoryLaunch, categoryPluginId, setCategoryPluginId, getCategoryChoice, setCategoryChoice, typeCategorySelection, setTypeCategorySelection, openSearch, searchLaunch, clearSearchLaunch, openSettings, openPluginImport, stack, push, replace, pop, muteOnStartup, setMuteOnStartup, volume, setVolume, muted, setMuted, theater, setTheater, fs, setFs, clean, setClean, strictSecurity, strictSecurityReady, securityPending, setStrictSecurity, rememberWindow, setRememberWindow, windowPreferencePending, error };
}
const Context = createContext<ReturnType<typeof useApplication>>(null!);
export const useStore = () => useContext(Context);
export function AppProvider({children}: {children: React.ReactNode}) { const value = useApplication(); return <Context.Provider value={value}>{children}</Context.Provider>; }
