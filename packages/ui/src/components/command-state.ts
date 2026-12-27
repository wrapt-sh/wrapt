// The palette's selection logic, pure so it can be tested without a DOM (ADR-0026, "Command palette").

export type Move = 'next' | 'prev' | 'first' | 'last';

/** The id after a navigation key. Wraps at both ends; from nothing, `next` is first and `prev` is last. */
export function moveActive(
  ids: readonly string[],
  current: string | null,
  move: Move,
): string | null {
  const last = ids.length - 1;
  if (last < 0) return null;
  if (move === 'first') return ids[0] ?? null;
  if (move === 'last') return ids[last] ?? null;
  const at = current === null ? -1 : ids.indexOf(current);
  if (at < 0) return (move === 'next' ? ids[0] : ids[last]) ?? null;
  const to = move === 'next' ? (at === last ? 0 : at + 1) : at === 0 ? last : at - 1;
  return ids[to] ?? null;
}

export interface ResolveOptions {
  /** The user pressed a navigation key or pointed at an item since the last input change (or a caller set the id). */
  moved: boolean;
  /** The query is not empty. */
  filtering: boolean;
}

/**
 * The active id once the items are known. The selection never jumps to another row: a moved
 * selection that is still present stays on its item, wherever it now sits. Otherwise the first
 * item is active (the user has not moved since the query changed, or the active id is gone), except
 * that with an empty query and no movement nothing is active yet.
 */
export function resolveActive(
  ids: readonly string[],
  current: string | null,
  { moved, filtering }: ResolveOptions,
): string | null {
  if (ids.length === 0) return null;
  if (moved && current !== null && ids.includes(current)) return current;
  if (moved || filtering) return ids[0] ?? null;
  return null;
}

const hex = (s: string) =>
  Array.from(new TextEncoder().encode(s), (b) => b.toString(16).padStart(2, '0')).join('');

/** A DOM id for an option: stable, unique per item id, and valid for any string (hex of its UTF-8). */
export const optionDomId = (listboxId: string, itemId: string) => `${listboxId}-${hex(itemId)}`;

/** A DOM id for a group's label. The `g` keeps it apart from option ids. */
export const groupLabelDomId = (listboxId: string, groupId: string) =>
  `${listboxId}-g${hex(groupId)}`;

export interface LayoutGroup<T extends { id: string }> {
  id: string;
  label: string;
  items: readonly T[];
}

export interface Row {
  kind: 'label' | 'item';
  /** Index into `groups` (without the empty ones). */
  group: number;
  /** Index among all items for item rows, -1 for labels. */
  item: number;
}

export interface Layout<T extends { id: string }> {
  /** The non-empty groups. */
  groups: LayoutGroup<T>[];
  /** Item ids in display order. */
  ids: string[];
  /** One row per group label and per item, in display order (what the virtualiser lays out). */
  rows: Row[];
  /** Row index of each group's label. */
  groupStart: number[];
  /** Row index of each item. */
  itemRow: number[];
}

export function buildLayout<T extends { id: string }>(input: readonly LayoutGroup<T>[]): Layout<T> {
  const groups = input.filter((g) => g.items.length > 0);
  const ids: string[] = [];
  const rows: Row[] = [];
  const groupStart: number[] = [];
  const itemRow: number[] = [];
  groups.forEach((group, g) => {
    groupStart.push(rows.length);
    rows.push({ kind: 'label', group: g, item: -1 });
    for (const item of group.items) {
      itemRow.push(rows.length);
      rows.push({ kind: 'item', group: g, item: ids.length });
      ids.push(item.id);
    }
  });
  return { groups, ids, rows, groupStart, itemRow };
}
