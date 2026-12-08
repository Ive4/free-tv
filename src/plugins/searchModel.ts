import type { MediaItem } from "./protocol";
export interface SearchHit { pluginId: string; item: MediaItem }
export interface SearchGroup { readonly key: string; readonly hits: readonly SearchHit[] }

export function normalizedTitle(title: string) { return title.normalize("NFKC").replace(/[\p{P}\p{Z}\s]/gu, "").toLowerCase(); }
export function searchHitKey({ pluginId, item }: SearchHit): string {
  return JSON.stringify([pluginId, item.id]);
}

type GroupSlot = Pick<MediaItem, "year" | "type"> & { index: number; key: string };

export class SearchIndex {
  private readonly byTitle = new Map<string, GroupSlot[]>();
  private readonly seen = new Set<string>();
  private groups: readonly SearchGroup[] = [];
  private groupCount = 0;

  append(hits: readonly SearchHit[]): readonly SearchGroup[] {
    const changed = new Map<GroupSlot, SearchHit[]>();
    for (const hit of hits) {
      const key = searchHitKey(hit);
      if (this.seen.has(key)) continue;
      this.seen.add(key);

      const { year, type } = hit.item;
      const title = normalizedTitle(hit.item.title);
      const candidates = this.byTitle.get(title) ?? [];
      let slot = candidates.find(candidate =>
        (year === undefined || candidate.year === undefined || year === candidate.year)
        && (type === undefined || candidate.type === undefined || type === candidate.type)
      );
      if (!slot) {
        slot = { index: this.groupCount++, key, year, type };
        candidates.push(slot);
        this.byTitle.set(title, candidates);
      }
      slot.year ??= year;
      slot.type ??= type;

      let members = changed.get(slot);
      if (!members) {
        members = [...(this.groups[slot.index]?.hits ?? [])];
        changed.set(slot, members);
      }
      members.push(hit);
    }

    if (changed.size) {
      const next = this.groups.slice();
      for (const [{ index, key }, members] of changed) next[index] = { key, hits: members };
      this.groups = next;
    }
    return this.groups;
  }
}
