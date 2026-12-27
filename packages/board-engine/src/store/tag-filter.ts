import { normalizeTags, readTags } from '../model/item-data.ts';
import type { BoardItem } from '../model/types.ts';

/*
 * The tag filter model (BD7a): a pure function of the items and the selected tags, so the find bar
 * and the canvas dim the same items. Tags live in `d.tags`; matching ignores case and an item
 * matches when it carries ANY of the selected tags. An empty selection matches everything.
 */

export interface TagCount {
  tag: string;
  count: number;
}

function key(tag: string): string {
  return tag.toLowerCase();
}

/** The tags of an item (normalised; none when `d.tags` is missing or unusable). */
export function itemTags(item: Pick<BoardItem, 'd'>): string[] {
  return readTags(item.d);
}

/**
 * Every tag on the board with the number of items carrying it, most used first, then by name.
 * Tags that differ only in case count as one, shown as first written.
 */
export function collectTags(items: readonly Pick<BoardItem, 'd'>[]): TagCount[] {
  const counts = new Map<string, TagCount>();
  for (const item of items) {
    for (const tag of itemTags(item)) {
      const entry = counts.get(key(tag));
      if (entry) entry.count += 1;
      else counts.set(key(tag), { tag, count: 1 });
    }
  }
  return [...counts.values()].sort(
    (a, b) => b.count - a.count || a.tag.toLowerCase().localeCompare(b.tag.toLowerCase()),
  );
}

/** Whether an item passes the filter: no selection, or any selected tag on the item. */
export function matchesTagFilter(item: Pick<BoardItem, 'd'>, selected: readonly string[]): boolean {
  if (selected.length === 0) return true;
  const wanted = new Set(selected.map(key));
  return itemTags(item).some((tag) => wanted.has(key(tag)));
}

/** Ids of the items that do NOT match (the canvas dims these); empty without a selection. */
export function dimmedByTagFilter(
  items: readonly Pick<BoardItem, 'id' | 'd'>[],
  selected: readonly string[],
): Set<string> {
  const dimmed = new Set<string>();
  if (selected.length === 0) return dimmed;
  for (const item of items) if (!matchesTagFilter(item, selected)) dimmed.add(item.id);
  return dimmed;
}

/** Adds the tag to the selection, or removes it when it is there (ignoring case). */
export function toggleTag(selected: readonly string[], tag: string): string[] {
  const wanted = key(tag.trim());
  if (selected.some((entry) => key(entry) === wanted)) {
    return selected.filter((entry) => key(entry) !== wanted);
  }
  return [...selected, ...normalizeTags([tag])];
}

/** The selection from the `?tag=` search param (comma separated; undefined: none). */
export function parseTagParam(param: string | undefined): string[] {
  return param === undefined ? [] : normalizeTags(param.split(','));
}

/** The `?tag=` value of a selection; undefined for none (the param is then left out). */
export function formatTagParam(selected: readonly string[]): string | undefined {
  const tags = normalizeTags(selected);
  return tags.length === 0 ? undefined : tags.join(',');
}
