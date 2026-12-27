import * as Y from 'yjs';
import { compareRank } from '../model/rank.ts';
import type { BoardItem } from '../model/types.ts';

/** The read model of a board: items in `(z, id)` order, and the same items by id. */
export interface Snapshot {
  /** Items in `(z, id)` order. */
  list: readonly BoardItem[];
  /** The same items by id; iteration order is `(z, id)` too. */
  byId: ReadonlyMap<string, BoardItem>;
}

/**
 * Up to this many items whose membership or rank changed are spliced into the list by binary
 * search; more than that and the patched values are sorted instead.
 */
export const PATCH_SORT_LIMIT = 64;

/**
 * Ids of the items that a batch of `observeDeep` events touched: every key of an event on the
 * `items` map (added, deleted, replaced items) and the first path segment of any deeper event
 * (a change inside an item, its text fragment `tx` and its connector label `c.lb` included).
 */
export function changedItemIds(
  events: readonly Y.YEvent<Y.AbstractType<unknown>>[],
  itemsMap: Y.Map<Y.Map<unknown>>,
): Set<string> {
  const ids = new Set<string>();
  for (const event of events) {
    if (event.target === itemsMap) {
      if (event instanceof Y.YMapEvent) {
        for (const key of event.keysChanged as Set<string>) ids.add(key);
      }
      continue;
    }
    const first = event.path[0];
    if (typeof first === 'string') ids.add(first);
  }
  return ids;
}

// The first index whose item does not sort before `key`.
function lowerBound(list: readonly BoardItem[], key: BoardItem): number {
  let low = 0;
  let high = list.length;
  while (low < high) {
    const mid = (low + high) >>> 1;
    const probe = list[mid];
    if (probe && compareRank(probe, key) < 0) low = mid + 1;
    else high = mid;
  }
  return low;
}

// The index of `old` in a list sorted by `(z, id)`.
function indexOfItem(list: readonly BoardItem[], old: BoardItem): number {
  const at = lowerBound(list, old);
  if (list[at]?.id === old.id) return at;
  return list.findIndex((entry) => entry.id === old.id);
}

function fromList(list: readonly BoardItem[]): Snapshot {
  return { list, byId: new Map(list.map((entry) => [entry.id, entry])) };
}

/**
 * Applies fresh reads to a snapshot. `next` maps each changed id to its new item, or to undefined
 * when the item is gone or has a type the engine does not know. Items outside `next` stay the
 * same objects, and `prev` is not modified.
 *
 * A content-only change (the item existed before and after with the same `z`) copies the list and
 * the map and replaces the entries in place. An add, a delete or a `z` change reports
 * `orderChanged`; up to `PATCH_SORT_LIMIT` such ids are spliced in by binary search, more are
 * sorted.
 */
export function patchSnapshot(
  prev: Snapshot,
  next: ReadonlyMap<string, BoardItem | undefined>,
): { snapshot: Snapshot; orderChanged: boolean } {
  const contentOnly: BoardItem[] = [];
  const removed: BoardItem[] = [];
  const inserted: BoardItem[] = [];
  for (const [id, after] of next) {
    const before = prev.byId.get(id);
    if (!before && !after) continue;
    if (before && after && before.z === after.z) {
      contentOnly.push(after);
      continue;
    }
    if (before) removed.push(before);
    if (after) inserted.push(after);
  }
  if (removed.length === 0 && inserted.length === 0 && contentOnly.length === 0) {
    return { snapshot: prev, orderChanged: false };
  }

  if (removed.length === 0 && inserted.length === 0) {
    const list = prev.list.slice();
    const byId = new Map(prev.byId);
    for (const after of contentOnly) {
      const at = indexOfItem(prev.list, after);
      if (at >= 0) list[at] = after;
      byId.set(after.id, after);
    }
    return { snapshot: { list, byId }, orderChanged: false };
  }

  if (Math.max(removed.length, inserted.length) <= PATCH_SORT_LIMIT) {
    const list = prev.list.slice();
    for (const old of removed) {
      const at = indexOfItem(list, old);
      if (at >= 0) list.splice(at, 1);
    }
    for (const after of contentOnly) {
      const at = indexOfItem(list, after);
      if (at >= 0) list[at] = after;
    }
    for (const after of inserted) list.splice(lowerBound(list, after), 0, after);
    return { snapshot: fromList(list), orderChanged: true };
  }

  const list: BoardItem[] = [];
  for (const entry of prev.list) {
    if (!next.has(entry.id)) list.push(entry);
  }
  for (const after of next.values()) if (after) list.push(after);
  list.sort(compareRank);
  return { snapshot: fromList(list), orderChanged: true };
}
