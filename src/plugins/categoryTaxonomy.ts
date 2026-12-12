import type { InstalledPlugin } from "./client";
import type { Category, MediaItem } from "./protocol";

export type VideoCategoryType =
  | "movie"
  | "series"
  | "anime"
  | "short"
  | "variety"
  | "documentary"
  | "live"
  | "other";

export const VIDEO_CATEGORY_TYPES: readonly { id: VideoCategoryType; label: string }[] = [
  { id: "movie", label: "电影" },
  { id: "series", label: "剧集" },
  { id: "anime", label: "番剧" },
  { id: "short", label: "短剧" },
  { id: "variety", label: "综艺" },
  { id: "documentary", label: "纪录片" },
  { id: "live", label: "直播" },
  { id: "other", label: "其它" },
];

const VALID_TYPE_SET = new Set<VideoCategoryType>(VIDEO_CATEGORY_TYPES.map(t => t.id));
const OVERRIDE_STORAGE_KEY = "hpp.categoryTaxonomyOverrides";

export interface ClassifiedCategory {
  pluginId: string;
  categoryId: string;
  label: string;
  parentLabel?: string;
  types: VideoCategoryType[];
  subTags: string[];
  confidence: "high" | "medium" | "low";
  mature: boolean;
  isGeneral: boolean;
  overrideApplied?: boolean;
}

export interface CategoryOverrideMap {
  categories: Record<string, VideoCategoryType[] | "exclude">;
  excludedPlugins: Record<string, boolean>;
}

export function emptyCategoryOverrides(): CategoryOverrideMap {
  return { categories: {}, excludedPlugins: {} };
}

export const overrideKey = (pluginId: string, categoryId: string) => `${pluginId}\0${categoryId}`;
export const aiCategoryKey = (pluginId: string, categoryId: string) => `${pluginId}::${categoryId}`;

function isValidTypeList(value: unknown): value is VideoCategoryType[] {
  return Array.isArray(value)
    && value.length > 0
    && value.every((item): item is VideoCategoryType => typeof item === "string" && VALID_TYPE_SET.has(item as VideoCategoryType));
}

export function readCategoryOverrides(): CategoryOverrideMap {
  try {
    if (typeof localStorage === "undefined") return emptyCategoryOverrides();
    const raw = JSON.parse(localStorage.getItem(OVERRIDE_STORAGE_KEY) || "{}");
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return emptyCategoryOverrides();
    const categories: Record<string, VideoCategoryType[] | "exclude"> = {};
    if (raw.categories && typeof raw.categories === "object" && !Array.isArray(raw.categories)) {
      for (const [key, value] of Object.entries(raw.categories as Record<string, unknown>)) {
        if (value === "exclude") {
          categories[key] = "exclude";
        } else if (isValidTypeList(value)) {
          categories[key] = [...new Set(value)];
        }
      }
    }
    const excludedPlugins: Record<string, boolean> = {};
    if (raw.excludedPlugins && typeof raw.excludedPlugins === "object" && !Array.isArray(raw.excludedPlugins)) {
      for (const [key, value] of Object.entries(raw.excludedPlugins as Record<string, unknown>)) {
        if (value === true) excludedPlugins[key] = true;
      }
    }
    return { categories, excludedPlugins };
  } catch {
    return emptyCategoryOverrides();
  }
}

export function writeCategoryOverrides(overrides: CategoryOverrideMap): void {
  try {
    if (typeof localStorage === "undefined") return;
    localStorage.setItem(OVERRIDE_STORAGE_KEY, JSON.stringify(overrides));
  } catch {
    // Keep category browsing functional even if storage quota is exceeded.
  }
}

function normalizeLabel(value: string): string {
  return value.normalize("NFKC").trim().toLowerCase();
}

const SENSITIVE_ZH_RE = /(?:伦理|福利|里番|肉番|色情|情色|成人|午夜|写真|无码|有码|三级|限制级|偷拍|自拍|女优|麻豆|国产传媒|日韩伦理|港台伦理|香港伦理|日本伦理|韩国伦理)/i;
const SENSITIVE_EN_RE = /(?:\b(?:av|jav|nsfw|r18|hentai|porn|adult|erotic|xxx)\b|(?:^|[^a-z0-9])18\+(?=$|[^a-z0-9]))/i;

export function isSensitiveLabel(label: string): boolean {
  const normalized = normalizeLabel(label);
  return SENSITIVE_ZH_RE.test(normalized) || SENSITIVE_EN_RE.test(normalized);
}

const SHORT_TROPE_RE = /(?:女频|男频|女频恋爱|反转爽剧|爽文|爽剧|年代穿越|脑洞悬疑|脑洞|古装仙侠|现代都市|都市情感|都市脑洞|战神|赘婿|甜宠|虐恋|逆袭|重生|闪婚|萌宝|豪门|霸总|神豪|修仙|穿越|职场商战|复仇|权谋|短剧|微短剧)/i;
const TRADITIONAL_UMBRELLA_RE = /(?:电影|电影片|连续剧|电视剧|综艺|纪录片|记录片|动漫|番剧)/i;
const ANIME_CUE_RE = /(?:动漫|番剧|国漫|日漫|美漫|新番|剧场版|ova|完结动漫|连载动漫|anime|bangumi)/i;
const NON_ANIME_UMBRELLA_RE = /(?:电影|电影片|连续剧|电视剧|短剧|微短剧|综艺|纪录片|记录片)/i;

interface SourceProfile {
  isPureShortDramaSite: boolean;
  isPureAnimeSite: boolean;
  nameHint: VideoCategoryType | null;
}

function inferNameHint(plugin: InstalledPlugin): VideoCategoryType | null {
  const text = normalizeLabel([plugin.meta.name, plugin.meta.description || ""].join(" "));
  if (/(?:短剧|微短剧|爽剧|红果|河马|short\s*drama|reels)/i.test(text)) return "short";
  if (/(?:动漫|番剧|次元|anime|bangumi)/i.test(text)) return "anime";
  if (/(?:纪录片|纪实|documentary)/i.test(text)) return "documentary";
  if (/(?:综艺|variety)/i.test(text)) return "variety";
  return null;
}

interface FlattenedCategory {
  id: string;
  label: string;
  parentLabel?: string;
}

function flattenCategories(tree: readonly Category[]): FlattenedCategory[] {
  const result: FlattenedCategory[] = [];
  for (const root of tree) {
    if (root.children?.length) {
      for (const child of root.children) {
        result.push({ id: child.id, label: child.label, parentLabel: root.label });
      }
    } else {
      result.push({ id: root.id, label: root.label });
    }
  }
  return result;
}

function inferSourceProfile(plugin: InstalledPlugin, flat: readonly FlattenedCategory[]): SourceProfile {
  const nameHint = inferNameHint(plugin);
  let shortTropeCount = 0;
  let traditionalUmbrellaCount = 0;
  let animeCueCount = 0;
  let nonAnimeUmbrellaCount = 0;

  for (const entry of flat) {
    const combined = normalizeLabel(entry.parentLabel ? `${entry.parentLabel} ${entry.label}` : entry.label);
    if (SHORT_TROPE_RE.test(combined)) shortTropeCount++;
    if (TRADITIONAL_UMBRELLA_RE.test(combined)) traditionalUmbrellaCount++;
    if (ANIME_CUE_RE.test(combined)) animeCueCount++;
    if (NON_ANIME_UMBRELLA_RE.test(combined)) nonAnimeUmbrellaCount++;
  }

  const isKazumi = plugin.origin?.kind === "kazumi";
  const isPureShortDramaSite =
    (shortTropeCount >= 2 && traditionalUmbrellaCount === 0)
    || (nameHint === "short" && traditionalUmbrellaCount === 0);
  const isPureAnimeSite =
    isKazumi
    || (animeCueCount >= 2 && nonAnimeUmbrellaCount === 0)
    || (nameHint === "anime" && nonAnimeUmbrellaCount === 0);

  return { isPureShortDramaSite, isPureAnimeSite, nameHint };
}

const MULTI_ANIME_MOVIE_RE = /(?:动画电影|动漫电影|剧场版动画|animated\s*movie|anime\s*movie)/i;
const SHORT_STRONG_RE = /(?:短剧|微短剧|爽文短剧|反转爽剧|女频恋爱|男频逆袭|竖屏短剧|抖音短剧|快手短剧|红果短剧|番茄短剧|短视频|小视频|short\s*drama|shorts?|reels?|年代穿越|脑洞悬疑|爽文)/i;
const SHORT_PURE_SITE_RE = /(?:古装仙侠|现代都市|都市情感|都市脑洞|都市|古装|悬疑|言情|甜宠|战神|赘婿|逆袭|重生|情感|热播|最新|完结|排行|全部|女频|男频|虐恋|闪婚|萌宝|豪门|霸总|神豪|修仙|穿越|职场商战|复仇|权谋|脑洞)/i;
const ANIME_RE = /(?:动漫|番剧|国漫|日漫|美漫|新番|动画片|动画|二次元|anime|bangumi|cartoon|animation)/i;
const DOCUMENTARY_RE = /(?:纪录片|记录片|纪实|科教|探索发现|documentar(?:y|ies))/i;
const VARIETY_RE = /(?:综艺|真人秀|脱口秀|晚会|选秀|相声小品|variety|reality|talk\s*show)/i;
const SERIES_RE = /(?:连续剧|电视剧|剧集|国产剧|大陆剧|内地剧|港剧|台剧|港台剧|香港剧|台湾剧|韩剧|韩国剧|日剧|日本剧|日韩剧|美剧|欧美剧|泰剧|泰国剧|海外剧|东南亚剧|新马剧|英剧|网剧|tv\s*shows?|series|dramas?|k-?drama|c-?drama|j-?drama)/i;
const MOVIE_RE = /(?:电影|电影片|影片|院线|大片|动作片|喜剧片|爱情片|科幻片|恐怖片|惊悚片|剧情片|战争片|犯罪片|悬疑片|奇幻片|冒险片|灾难片|武侠片|古装片|西部片|歌舞片|家庭片|传记片|历史片|体育片|微电影|蓝光电影|4k电影|高清电影|movies?|films?|cinema)/i;
const LIVE_RE = /(?:直播|电视直播|卫视|央视|地方台|体育直播|赛事直播|iptv|live\s*tv|\blive\b)/i;

const UMBRELLA_EXACT_SET = new Set([
  "电影", "电影片", "全部电影",
  "连续剧", "电视剧", "剧集", "全部剧集",
  "动漫", "番剧", "全部动漫",
  "短剧", "爽文短剧", "微短剧", "全部短剧",
  "综艺", "全部综艺",
  "纪录片", "记录片", "全部纪录片",
  "直播", "全部", "最新", "最近更新", "推荐", "热门", "精选",
]);

function matchDirectTypes(
  rawLabel: string,
  profile: SourceProfile,
): { types: VideoCategoryType[]; confidence: "high" | "medium" } | null {
  const normalized = normalizeLabel(rawLabel);
  if (!normalized) return null;

  if (MULTI_ANIME_MOVIE_RE.test(normalized)) {
    return { types: ["movie", "anime"], confidence: "high" };
  }
  if (profile.isPureAnimeSite && /剧场版/i.test(normalized)) {
    return { types: ["anime", "movie"], confidence: "high" };
  }

  if (SHORT_STRONG_RE.test(normalized)) {
    return { types: ["short"], confidence: "high" };
  }
  if (profile.isPureShortDramaSite && SHORT_PURE_SITE_RE.test(normalized)) {
    return { types: ["short"], confidence: "high" };
  }

  if (ANIME_RE.test(normalized)) {
    return { types: ["anime"], confidence: "high" };
  }
  if (DOCUMENTARY_RE.test(normalized)) {
    return { types: ["documentary"], confidence: "high" };
  }
  if (VARIETY_RE.test(normalized)) {
    return { types: ["variety"], confidence: "high" };
  }
  if (SERIES_RE.test(normalized)) {
    return { types: ["series"], confidence: "high" };
  }
  if (MOVIE_RE.test(normalized)) {
    return { types: ["movie"], confidence: "high" };
  }
  if (LIVE_RE.test(normalized)) {
    return { types: ["live"], confidence: "high" };
  }
  return null;
}

const SUBTAG_RULES: readonly [RegExp, string][] = [
  [/(?:国产剧|大陆剧|内地剧|国产|大陆|内地)/i, "国产"],
  [/(?:港台剧|香港剧|台湾剧|港剧|台剧|港台)/i, "港台"],
  [/(?:日韩剧|日韩动漫|日韩)/i, "日韩"],
  [/(?:韩剧|韩国剧|韩国)/i, "韩剧"],
  [/(?:日剧|日本剧|日本)/i, "日剧"],
  [/(?:美剧|欧美剧|欧美)/i, "欧美"],
  [/(?:泰剧|泰国剧|泰国)/i, "泰剧"],
  [/(?:英剧|英国)/i, "英剧"],
  [/(?:动作片|动作)/i, "动作"],
  [/(?:喜剧片|喜剧)/i, "喜剧"],
  [/(?:爱情片|爱情|言情)/i, "爱情"],
  [/(?:科幻片|科幻)/i, "科幻"],
  [/(?:恐怖片|恐怖)/i, "恐怖"],
  [/(?:惊悚片|惊悚)/i, "惊悚"],
  [/(?:剧情片|剧情)/i, "剧情"],
  [/(?:战争片|战争)/i, "战争"],
  [/(?:犯罪片|犯罪)/i, "犯罪"],
  [/(?:悬疑片|悬疑)/i, "悬疑"],
  [/(?:奇幻片|奇幻|魔幻)/i, "奇幻"],
  [/(?:冒险片|冒险)/i, "冒险"],
  [/(?:灾难片|灾难)/i, "灾难"],
  [/(?:武侠片|武侠)/i, "武侠"],
  [/(?:古装仙侠|仙侠)/i, "古装仙侠"],
  [/(?:古装片|古装)/i, "古装"],
  [/(?:女频恋爱|女频)/i, "女频恋爱"],
  [/(?:反转爽剧|爽剧|爽文)/i, "反转爽剧"],
  [/(?:现代都市|都市情感|都市)/i, "现代都市"],
  [/(?:年代穿越|穿越)/i, "年代穿越"],
  [/(?:脑洞悬疑|脑洞)/i, "脑洞悬疑"],
  [/(?:国漫|国产动漫)/i, "国漫"],
  [/(?:日漫|日本动漫)/i, "日漫"],
  [/(?:欧美动漫|美漫)/i, "美漫"],
  [/(?:新番|连载)/i, "新番连载"],
  [/剧场版/i, "剧场版"],
  [/4k/i, "4K"],
  [/(?:体育|赛事)/i, "体育"],
  [/(?:演唱会|mv)/i, "演唱会/MV"],
  [/解说/i, "解说"],
  [/(?:少儿|亲子|儿歌)/i, "少儿"],
];

function extractSubTags(
  label: string,
  confidence: "high" | "medium" | "low",
  isGeneral: boolean,
): string[] {
  if (isGeneral) return [];
  const normalized = normalizeLabel(label);
  const tags: string[] = [];
  for (const [pattern, tag] of SUBTAG_RULES) {
    if (pattern.test(normalized) && !tags.includes(tag)) {
      if (tag === "古装" && tags.includes("古装仙侠")) continue;
      if ((tag === "韩剧" || tag === "日剧") && tags.includes("日韩")) continue;
      tags.push(tag);
    }
  }
  if (!tags.length && !isGeneral && confidence !== "low") {
    const cleaned = label.trim().replace(/(?:电影|剧集|短剧|动漫)$/u, "").trim() || label.trim();
    if (cleaned.length >= 2 && cleaned.length <= 10 && !UMBRELLA_EXACT_SET.has(normalizeLabel(cleaned))) {
      tags.push(cleaned);
    }
  }
  return tags;
}

export function inferTypeAndSubTagFromLabel(
  label: string,
  fallbackType?: VideoCategoryType,
): { types: VideoCategoryType[]; subTags: string[] } {
  const direct = matchDirectTypes(label, { isPureShortDramaSite: false, isPureAnimeSite: false, nameHint: null });
  const subTags = extractSubTags(label, direct ? "high" : "medium", UMBRELLA_EXACT_SET.has(normalizeLabel(label)));
  return {
    types: direct ? direct.types : fallbackType ? [fallbackType] : [],
    subTags,
  };
}

export function classifyPluginCategories(
  plugin: InstalledPlugin,
  tree: readonly Category[],
  overrides: CategoryOverrideMap = emptyCategoryOverrides(),
): ClassifiedCategory[] {
  if (overrides.excludedPlugins[plugin.meta.id] === true) return [];
  const flat = flattenCategories(tree);
  if (!flat.length) return [];

  const profile = inferSourceProfile(plugin, flat);
  const results: ClassifiedCategory[] = [];

  for (const entry of flat) {
    const label = entry.label.trim();
    const parentLabel = entry.parentLabel?.trim() || undefined;
    const key = overrideKey(plugin.meta.id, entry.id);
    const mature = Boolean(plugin.meta.mature || isSensitiveLabel(label) || (parentLabel && isSensitiveLabel(parentLabel)));
    const isGeneral = UMBRELLA_EXACT_SET.has(normalizeLabel(label));

    const override = overrides.categories[key];
    if (override === "exclude") continue;
    if (isValidTypeList(override)) {
      results.push({
        pluginId: plugin.meta.id,
        categoryId: entry.id,
        label,
        parentLabel,
        types: [...override],
        subTags: extractSubTags(label, "high", isGeneral),
        confidence: "high",
        mature,
        isGeneral,
        overrideApplied: true,
      });
      continue;
    }

    let resolved: { types: VideoCategoryType[]; confidence: ClassifiedCategory["confidence"] } | null =
      matchDirectTypes(label, profile);
    if (!resolved && parentLabel) {
      resolved = matchDirectTypes(parentLabel, profile);
    }
    const finalResolved: { types: VideoCategoryType[]; confidence: ClassifiedCategory["confidence"] } = resolved ?? (
      profile.isPureShortDramaSite
        ? { types: ["short"], confidence: "medium" }
        : profile.isPureAnimeSite
          ? { types: ["anime"], confidence: "medium" }
          : profile.nameHint
            ? { types: [profile.nameHint], confidence: "medium" }
            : { types: ["other"], confidence: "low" }
    );

    results.push({
      pluginId: plugin.meta.id,
      categoryId: entry.id,
      label,
      parentLabel,
      types: finalResolved.types,
      subTags: extractSubTags(label, finalResolved.confidence, isGeneral),
      confidence: finalResolved.confidence,
      mature,
      isGeneral,
    });
  }

  return results;
}

const SHORT_SAMPLE_BADGE_RE = /(?:全|更新至第?|共)\s*(?:[5-9]\d|\d{3,})\s*集/;
const VARIETY_SAMPLE_BADGE_RE = /\d{4}[-/.]?\d{2}[-/.]?\d{2}期|第\s*\d+\s*期|纯享|加更/;
const MOVIE_SAMPLE_BADGE_RE = /^(?:HD|BD|TS|TC|4K|1080P|720P|蓝光|正片|超清|高清|抢先|中字|国语|粤语)/i;
const SERIES_SAMPLE_BADGE_RE = /(?:第|全|更新至)\s*(?:[1-4]?\d)\s*集/;

export function inferTypeFromSamples(items: readonly MediaItem[]): VideoCategoryType | null {
  if (items.length < 3) return null;

  const explicitCounts = new Map<VideoCategoryType, number>();
  for (const item of items) {
    if (item.type && item.type !== "other" && VALID_TYPE_SET.has(item.type)) {
      explicitCounts.set(item.type, (explicitCounts.get(item.type) ?? 0) + 1);
    }
  }
  let topType: VideoCategoryType | null = null;
  let topCount = 0;
  for (const [type, count] of explicitCounts) {
    if (count > topCount) {
      topType = type;
      topCount = count;
    }
  }
  if (topType && topCount / items.length >= 0.6) return topType;

  let shortCount = 0;
  let varietyCount = 0;
  let movieCount = 0;
  let seriesCount = 0;

  for (const item of items) {
    const badge = (item.badge || "").trim();
    const duration = item.durationSec;
    if (
      SHORT_SAMPLE_BADGE_RE.test(badge)
      || (typeof duration === "number" && duration >= 30 && duration <= 360)
      || (typeof item.episodeCount === "number" && item.episodeCount >= 50)
      || (typeof item.totalEpisodes === "number" && item.totalEpisodes >= 50)
    ) {
      shortCount++;
    } else if (VARIETY_SAMPLE_BADGE_RE.test(badge)) {
      varietyCount++;
    } else if (MOVIE_SAMPLE_BADGE_RE.test(badge) && !/[集期]/.test(badge)) {
      movieCount++;
    } else if (
      SERIES_SAMPLE_BADGE_RE.test(badge)
      || (typeof item.episodeCount === "number" && item.episodeCount >= 2 && item.episodeCount < 50)
    ) {
      seriesCount++;
    }
  }

  if (shortCount / items.length >= 0.5) return "short";
  if (varietyCount / items.length >= 0.5) return "variety";
  if (movieCount / items.length >= 0.6) return "movie";
  if (seriesCount / items.length >= 0.6) return "series";
  return null;
}

function sourceHealthTier(plugin: InstalledPlugin): number {
  const state = plugin.sourceCheck?.state;
  if (state === "available") return 0;
  if (!state) return 1;
  if (state === "review") return 2;
  return 3;
}

export function rankPluginsForType(
  plugins: readonly InstalledPlugin[],
  order: readonly string[],
): InstalledPlugin[] {
  const orderMap = new Map(order.map((id, index) => [id, index]));
  return [...plugins].sort((a, b) => {
    const tierDiff = sourceHealthTier(a) - sourceHealthTier(b);
    if (tierDiff !== 0) return tierDiff;
    if (sourceHealthTier(a) === 0) {
      const durA = a.sourceCheck?.durationMs ?? Number.POSITIVE_INFINITY;
      const durB = b.sourceCheck?.durationMs ?? Number.POSITIVE_INFINITY;
      if (durA !== durB) return durA - durB;
    }
    const idxA = orderMap.get(a.meta.id) ?? Number.MAX_SAFE_INTEGER;
    const idxB = orderMap.get(b.meta.id) ?? Number.MAX_SAFE_INTEGER;
    if (idxA !== idxB) return idxA - idxB;
    return a.meta.name.localeCompare(b.meta.name, "zh-CN");
  });
}

export function buildCategoryAiPrompt(
  items: readonly { pluginId: string; pluginName: string; categoryId: string; label: string; parentLabel?: string }[],
): string {
  const rows = items.map(item => ({
    key: aiCategoryKey(item.pluginId, item.categoryId),
    source: item.pluginName,
    label: item.parentLabel ? `${item.parentLabel} / ${item.label}` : item.label,
  }));
  return [
    "请将以下视频插件栏目按视频类型分类，只输出一个 JSON 对象，不要附加解释。",
    "可用类型值仅限：movie（电影）、series（剧集）、anime（番剧）、short（短剧）、variety（综艺）、documentary（纪录片）、live（直播）、other（其它）、\"exclude\"（排除不聚合）。",
    "输出格式示例：{ \"pluginId::categoryId\": [\"short\"], \"pluginId2::categoryId2\": \"exclude\" }",
    "待分类栏目清单：",
    JSON.stringify(rows, null, 2),
  ].join("\n");
}

function extractJsonCandidates(raw: string): string[] {
  const trimmed = raw.trim();
  const candidates: string[] = [];
  if (trimmed) candidates.push(trimmed);
  for (const match of trimmed.matchAll(/```(?:json)?\s*([\s\S]*?)```/gi)) {
    const body = match[1]?.trim();
    if (body) candidates.push(body);
  }
  const objStart = trimmed.indexOf("{");
  const objEnd = trimmed.lastIndexOf("}");
  if (objStart >= 0 && objEnd > objStart) candidates.push(trimmed.slice(objStart, objEnd + 1));
  const arrStart = trimmed.indexOf("[");
  const arrEnd = trimmed.lastIndexOf("]");
  if (arrStart >= 0 && arrEnd > arrStart) candidates.push(trimmed.slice(arrStart, arrEnd + 1));
  return candidates;
}

function normalizeBackfillValue(value: unknown): VideoCategoryType[] | "exclude" | null {
  if (value === "exclude") return "exclude";
  if (typeof value === "string") {
    const t = value.trim() as VideoCategoryType;
    return VALID_TYPE_SET.has(t) ? [t] : null;
  }
  if (Array.isArray(value)) {
    if (value.includes("exclude") && value.length === 1) return "exclude";
    const valid = [...new Set(value.filter((item): item is VideoCategoryType =>
      typeof item === "string" && VALID_TYPE_SET.has(item.trim() as VideoCategoryType),
    ).map(item => item.trim() as VideoCategoryType))];
    return valid.length ? valid : null;
  }
  return null;
}

export function parseCategoryAiBackfill(
  raw: string,
  validKeys: ReadonlySet<string>,
): { entries: Record<string, VideoCategoryType[] | "exclude">; appliedCount: number; ignoredCount: number } {
  let parsed: unknown;
  let foundJson = false;
  for (const candidate of extractJsonCandidates(raw)) {
    try {
      const value = JSON.parse(candidate);
      if (value && typeof value === "object") {
        parsed = value;
        foundJson = true;
        break;
      }
    } catch {
      // Try next JSON candidate slice.
    }
  }
  if (!foundJson) {
    throw new Error("无法解析 AI 返回的 JSON，请确认粘贴了有效的分类结果。");
  }

  const keyLookup = new Map<string, string>();
  for (const validKey of validKeys) {
    keyLookup.set(validKey, validKey);
    if (validKey.includes("\0")) {
      keyLookup.set(validKey.replace("\0", "::"), validKey);
    } else if (validKey.includes("::")) {
      keyLookup.set(validKey.replace("::", "\0"), validKey);
    }
  }

  const entries: Record<string, VideoCategoryType[] | "exclude"> = {};
  let appliedCount = 0;
  let ignoredCount = 0;

  if (Array.isArray(parsed)) {
    for (const row of parsed) {
      if (!row || typeof row !== "object" || Array.isArray(row)) {
        ignoredCount++;
        continue;
      }
      const record = row as Record<string, unknown>;
      const rawKey = typeof record.key === "string" ? record.key
        : typeof record.id === "string" ? record.id
          : typeof record.pluginId === "string" && typeof record.categoryId === "string"
            ? aiCategoryKey(record.pluginId, record.categoryId)
            : "";
      const canonicalKey = keyLookup.get(rawKey);
      const normalizedValue = normalizeBackfillValue(record.types ?? record.type);
      if (!canonicalKey || !normalizedValue) {
        ignoredCount++;
        continue;
      }
      entries[canonicalKey] = normalizedValue;
      appliedCount++;
    }
  } else {
    for (const [rawKey, rawValue] of Object.entries(parsed as Record<string, unknown>)) {
      const canonicalKey = keyLookup.get(rawKey);
      const normalizedValue = normalizeBackfillValue(rawValue);
      if (!canonicalKey || !normalizedValue) {
        ignoredCount++;
        continue;
      }
      entries[canonicalKey] = normalizedValue;
      appliedCount++;
    }
  }

  if (appliedCount === 0) {
    throw new Error("未匹配到任何有效的已知栏目或类型，请检查 JSON 键名与类型值。");
  }

  return { entries, appliedCount, ignoredCount };
}
