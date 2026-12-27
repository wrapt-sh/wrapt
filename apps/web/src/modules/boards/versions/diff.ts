import { ITEM_KIND_INFO, type BoardItem, type CardFaceResolver } from '@wrapt/board-engine';

/*
 * The difference between two sets of board items (BRD-FR-81): which items were added, removed or
 * changed from A to B, keyed by item id. Pure; the compare view paints it.
 */

/** The fields of an item that count as a change, with the name people see. Author and times are not content; stacking order and presentation are, as they change what is drawn. */
const FIELDS: readonly [name: string, read: (item: BoardItem) => unknown][] = [
  ['type', (item) => item.t],
  ['position and size', (item) => item.g],
  ['text', (item) => item.text],
  ['style', (item) => item.s],
  ['content', (item) => item.d],
  ['connector', (item) => item.c],
  ['lock', (item) => item.lock],
  ['stacking order', (item) => item.z],
  ['presentation', (item) => item.pr],
];

export interface ChangedItem {
  id: string;
  /** The item as it is in A and in B. */
  before: BoardItem;
  after: BoardItem;
  /** The names of the fields that differ, in a fixed order. */
  fields: string[];
}

export interface ItemDiff {
  added: BoardItem[];
  removed: BoardItem[];
  changed: ChangedItem[];
  unchanged: BoardItem[];
}

/** Deep equality of plain JSON-like values (objects compare by keys, not by key order). */
export function deepEqual(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (typeof a !== 'object' || typeof b !== 'object' || a === null || b === null) return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  if (Array.isArray(a) && Array.isArray(b)) {
    return a.length === b.length && a.every((value, index) => deepEqual(value, b[index]));
  }
  const left = a as Record<string, unknown>;
  const right = b as Record<string, unknown>;
  const keys = Object.keys(left);
  return (
    keys.length === Object.keys(right).length &&
    keys.every((key) => key in right && deepEqual(left[key], right[key]))
  );
}

/** The names of the fields that differ between two versions of the same item. */
export function changedFields(before: BoardItem, after: BoardItem): string[] {
  return FIELDS.filter(([, read]) => !deepEqual(read(before), read(after))).map(([name]) => name);
}

/** What changed from `a` to `b`. Each list keeps the order of the version it is read from. */
export function diffItems(a: readonly BoardItem[], b: readonly BoardItem[]): ItemDiff {
  const before = new Map(a.map((item) => [item.id, item]));
  const after = new Set(b.map((item) => item.id));
  const diff: ItemDiff = { added: [], removed: [], changed: [], unchanged: [] };
  for (const item of b) {
    const old = before.get(item.id);
    if (old === undefined) {
      diff.added.push(item);
      continue;
    }
    const fields = changedFields(old, item);
    if (fields.length === 0) diff.unchanged.push(item);
    else diff.changed.push({ id: item.id, before: old, after: item, fields });
  }
  for (const item of a) if (!after.has(item.id)) diff.removed.push(item);
  return diff;
}

/** True when the two sets are the same. */
export function isIdentical(diff: ItemDiff): boolean {
  return diff.added.length === 0 && diff.removed.length === 0 && diff.changed.length === 0;
}

/**
 * The name people see for an item: its text, or the live title of a card the viewer can read, or
 * the kind ("Sticky note"). Never an id; an unreadable card is "Unavailable card".
 */
export function itemName(item: BoardItem, face: CardFaceResolver): string {
  if (item.t === 'ref_card') {
    const shown = face(item);
    return shown.available && shown.title !== '' ? shown.title : 'Unavailable card';
  }
  const text = item.text.trim().split('\n')[0] ?? '';
  const title = item.d['title'];
  const named = text !== '' ? text : typeof title === 'string' ? title.trim() : '';
  const kind = ITEM_KIND_INFO[item.t].label;
  if (named === '') return kind;
  return named.length > 40 ? `${named.slice(0, 39)}…` : named;
}

/** The kind label of an item ("Sticky note"). */
export function itemKind(item: BoardItem): string {
  return ITEM_KIND_INFO[item.t].label;
}
