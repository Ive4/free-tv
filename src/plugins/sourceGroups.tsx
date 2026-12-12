import type { InstalledPlugin, SourceCheck } from "./client";

export type SourceType = "聚合" | "TVBox" | "FreeTV" | "Kazumi" | "Miru" | "M3U";

const manifestNames: Record<SourceType, string> = {
  "聚合": "聚合清单",
  "FreeTV": "FreeTV 列表",
  TVBox: "TVBox 配置",
  Kazumi: "Kazumi 规则列表",
  Miru: "Miru 扩展列表",
  M3U: "M3U 直播列表",
};

export function sourceType(plugin: InstalledPlugin): SourceType {
  switch (plugin.origin?.kind) {
    case "tvbox":
    case "tvbox-js":
      return "TVBox";
    case "kazumi":
      return "Kazumi";
    case "miru":
      return "Miru";
    case "m3u":
      return "M3U";
    default:
      return "FreeTV";
  }
}

export function SourceTypeLabel({ type }: { type: SourceType }) {
  return <span className="source-type-label" data-type={type}>{type}</span>;
}

export const sourceCheckLabels: Record<SourceCheck["state"], string> = {
  available: "可用",
  review: "待复测",
  unavailable: "无效",
};

export function SourceCheckLabel({ check }: { check: SourceCheck }) {
  const latency = check.state === "available" && typeof check.durationMs === "number" ? ` · ${check.durationMs}ms` : "";
  return <span className="source-check-label" data-state={check.state} title={check.reason}>
    {sourceCheckLabels[check.state]}{latency}
  </span>;
}

export interface SourceGroup {
  key: string;
  type: SourceType;
  name: string;
  address?: string;
  plugins: [InstalledPlugin, ...InstalledPlugin[]];
}

function listKey(address: string) {
  if (!/^https?:\/\//i.test(address)) return address;
  try {
    const url = new URL(address);
    url.hash = "";
    return url.href;
  } catch {
    return address;
  }
}

export function groupPlugins(plugins: InstalledPlugin[]) {
  const groups = new Map<string, SourceGroup>();
  for (const plugin of plugins) {
    const collection = plugin.origin?.collection;
    const address = collection || plugin.origin?.manifest;
    const type: SourceType = collection ? "聚合" : sourceType(plugin);
    const key = address ? JSON.stringify([collection ? "collection" : type, listKey(address)]) : plugin.meta.id;
    const existing = groups.get(key);
    if (existing) {
      existing.plugins.push(plugin);
    } else {
      const name = (collection ? plugin.origin?.collectionName : plugin.origin?.manifestName) || manifestNames[type];
      groups.set(key, { key, type, name, address, plugins: [plugin] });
    }
  }
  return [...groups.values()];
}

export function filterGroup(group: SourceGroup, query: string, include: (p: InstalledPlugin) => boolean) {
  const matchesList = !!group.address && [group.name, group.address, group.type]
    .some(text => text.toLocaleLowerCase().includes(query));
  return group.plugins.filter(plugin => include(plugin) && (!query || matchesList
    || [plugin.meta.name, plugin.origin?.location || "", group.type, sourceType(plugin)].some(text => text.toLocaleLowerCase().includes(query))));
}
