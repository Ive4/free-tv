import type { InstalledPlugin } from "./client";
import type { Category, MediaItem } from "./protocol";
import {
  classifyPluginCategories,
  inferTypeAndSubTagFromLabel,
  VIDEO_CATEGORY_TYPES,
  type ClassifiedCategory,
  type VideoCategoryType,
} from "./categoryTaxonomy";
import type { TypeBucket } from "./useCategoryDirectoryIndex";

export interface DetailCategoryChip {
  key: string;
  label: string;
  mediaType?: VideoCategoryType;
}

export interface CategoryLaunchTarget {
  pluginId: string;
  label: string;
  mediaType?: VideoCategoryType;
  itemType?: VideoCategoryType;
  nonce: string;
}

export interface SearchLaunchTarget {
  query: string;
  nonce: string;
}

const TYPE_LABEL_MAP = new Map<VideoCategoryType, string>(
  VIDEO_CATEGORY_TYPES.map(entry => [entry.id, entry.label]),
);

const SUFFIX_RE = /(?:电影|剧集|连续剧|电视剧|动漫|番剧|短剧|微短剧|综艺|纪录片|记录片|频道|专区|栏目|片|剧|区|类)$/u;

export function normalizeCategoryText(value: string): string {
  return value.normalize("NFKC").trim().toLowerCase();
}

function stripCategorySuffix(value: string): string {
  const normalized = normalizeCategoryText(value);
  const stripped = normalized.replace(SUFFIX_RE, "").trim();
  return stripped.length >= 2 ? stripped : normalized;
}

function labelsMatch(a: string, b: string, allowStripped: boolean): boolean {
  const na = normalizeCategoryText(a);
  const nb = normalizeCategoryText(b);
  if (!na || !nb) return false;
  if (na === nb) return true;
  if (!allowStripped) return false;
  return stripCategorySuffix(na) === stripCategorySuffix(nb);
}

/** Build deduplicated clickable category/tag chips for a work's detail view. */
export function detailCategoryChips(item: Pick<MediaItem, "type" | "tags"> | null | undefined): DetailCategoryChip[] {
  if (!item) return [];
  const type = item.type && item.type !== "other" ? item.type : undefined;
  const typeLabel = type ? TYPE_LABEL_MAP.get(type) : undefined;
  const typeNorm = typeLabel ? normalizeCategoryText(typeLabel) : "";

  const chips: DetailCategoryChip[] = [];
  const seen = new Set<string>();
  let includedType = false;

  for (const rawTag of item.tags ?? []) {
    const label = rawTag.trim();
    const norm = normalizeCategoryText(label);
    if (!norm || seen.has(norm)) continue;
    seen.add(norm);
    const matchesType = !!type && norm === typeNorm;
    if (matchesType) includedType = true;
    chips.push({
      key: `tag:${norm}`,
      label,
      ...(matchesType ? { mediaType: type } : {}),
    });
  }

  if (type && typeLabel && !includedType) {
    chips.unshift({
      key: `type:${type}`,
      label: typeLabel,
      mediaType: type,
    });
  }

  return chips;
}

interface CategoryCandidate {
  category: Category;
  selectCategory: Category;
  isLeaf: boolean;
}

function collectCategoryCandidates(tree: readonly Category[]): CategoryCandidate[] {
  const list: CategoryCandidate[] = [];
  for (const root of tree) {
    if (root.children?.length) {
      for (const child of root.children) {
        list.push({ category: child, selectCategory: child, isLeaf: true });
      }
      list.push({ category: root, selectCategory: root.children[0], isLeaf: false });
    } else {
      list.push({ category: root, selectCategory: root, isLeaf: true });
    }
  }
  return list;
}

/** Resolve a clicked detail chip against a plugin's category tree in source mode. */
export function resolveSourceCategoryTarget(
  tree: readonly Category[],
  target: CategoryLaunchTarget,
  plugin?: InstalledPlugin,
): { category: Category; filters?: Record<string, string[]> } | null {
  if (!tree.length) return null;
  const candidates = collectCategoryCandidates(tree);
  const leaves = candidates.filter(c => c.isLeaf);
  const parents = candidates.filter(c => !c.isLeaf);

  const exactId = candidates.find(c => c.category.id === target.label);
  if (exactId) return { category: exactId.selectCategory };

  for (const allowStripped of [false, true]) {
    for (const pool of [leaves, parents]) {
      const hit = pool.find(c => labelsMatch(c.category.label, target.label, allowStripped));
      if (hit) return { category: hit.selectCategory };
    }
  }

  const classified = plugin ? classifyPluginCategories(plugin, tree) : [];
  const preferredType = target.mediaType ?? target.itemType;
  const classifiedById = new Map(classified.map(entry => [entry.categoryId, entry]));

  // Check inline category filters (e.g. a genre option under "电影") when no category title matched directly.
  const orderedForFilters = preferredType
    ? [...candidates].sort((a, b) => {
        const aMatch = classifiedById.get(a.selectCategory.id)?.types.includes(preferredType) ? 0 : 1;
        const bMatch = classifiedById.get(b.selectCategory.id)?.types.includes(preferredType) ? 0 : 1;
        return aMatch - bMatch;
      })
    : candidates;

  for (const allowStripped of [false, true]) {
    for (const candidate of orderedForFilters) {
      for (const filter of candidate.selectCategory.filters ?? []) {
        const option = filter.options.find(opt => labelsMatch(opt.label, target.label, allowStripped));
        if (option) {
          return {
            category: candidate.selectCategory,
            filters: { [filter.id]: [option.id] },
          };
        }
      }
    }
  }

  // Match by MediaType when the user clicked a type badge (or when no search fallback exists).
  const lookupType = target.mediaType ?? (!plugin?.methods.includes("search.search") ? target.itemType : undefined);
  if (lookupType && classified.length) {
    const typeMatches = classified.filter(entry => entry.types.includes(lookupType));
    if (typeMatches.length) {
      const best =
        typeMatches.find(entry => entry.isGeneral)
        ?? typeMatches.find(entry => entry.confidence === "high")
        ?? typeMatches[0];
      const match = candidates.find(c => c.selectCategory.id === best.categoryId);
      if (match) return { category: match.selectCategory };
    }
  }

  return null;
}

export type TypeCategoryResolution =
  | { kind: "inspect"; plugin: InstalledPlugin; category: ClassifiedCategory }
  | { kind: "type"; type: VideoCategoryType; subTag?: string }
  | { kind: "search"; query: string };

/** Resolve a clicked detail chip in type-based category mode. */
export function resolveTypeCategoryTarget(
  index: {
    allCategories: readonly ClassifiedCategory[];
    byType: Record<VideoCategoryType, TypeBucket>;
  },
  availableMap: ReadonlyMap<string, InstalledPlugin>,
  target: CategoryLaunchTarget,
): TypeCategoryResolution {
  if (target.mediaType) {
    return { kind: "type", type: target.mediaType };
  }

  const pluginCategories = index.allCategories.filter(cat => cat.pluginId === target.pluginId);
  const targetPlugin = availableMap.get(target.pluginId);
  if (targetPlugin && pluginCategories.length) {
    for (const allowStripped of [false, true]) {
      const hit = pluginCategories.find(cat => labelsMatch(cat.label, target.label, allowStripped));
      if (hit) {
        return { kind: "inspect", plugin: targetPlugin, category: hit };
      }
    }
  }

  const hint = inferTypeAndSubTagFromLabel(target.label, target.itemType);
  const candidateTypes = hint.types.length ? hint.types : target.itemType ? [target.itemType] : [];

  for (const type of candidateTypes) {
    const bucket = index.byType[type];
    const subTag =
      bucket.subTags.find(tag => normalizeCategoryText(tag) === normalizeCategoryText(target.label))
      ?? hint.subTags.find(tag => bucket.subTags.includes(tag));
    if (subTag) {
      return { kind: "type", type, subTag };
    }
  }

  const normalizedQuery = normalizeCategoryText(target.label);
  if (normalizedQuery) {
    const hasAnyCategoryMatch = index.allCategories.some(cat => {
      const pluginName = availableMap.get(cat.pluginId)?.meta.name ?? "";
      const haystack = `${cat.label} ${cat.parentLabel ?? ""} ${cat.subTags.join(" ")} ${pluginName}`.normalize("NFKC").toLowerCase();
      return haystack.includes(normalizedQuery);
    });
    if (hasAnyCategoryMatch) {
      return { kind: "search", query: target.label };
    }
  }

  if (candidateTypes.length) {
    return { kind: "type", type: candidateTypes[0] };
  }

  return { kind: "search", query: target.label };
}
