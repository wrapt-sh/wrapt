import type { InboxItem, InboxTab } from './api';

export interface InboxRow {
  key: string;
  item: InboxItem;
}
export const collapses = (tab: InboxTab): boolean => tab !== 'done' && tab !== 'snoozed';
export function rowKey(item: InboxItem, tab: InboxTab): string {
  return collapses(tab) && item.group_key != null ? `g:${item.group_key}` : `i:${item.id}`;
}
/** Carry the tab's row identity into selections and writes; a snoozed group member stays an id target. */
export function rowsForTab(items: readonly InboxItem[], tab: InboxTab): InboxRow[] {
  return items.map((item) => ({ key: rowKey(item, tab), item }));
}
export function targetsFor(rows: readonly InboxRow[]): { ids: string[]; group_keys: string[] } {
  return {
    ids: [...new Set(rows.filter((r) => !r.key.startsWith('g:')).map((r) => r.item.id))],
    group_keys: [...new Set(rows.filter((r) => r.key.startsWith('g:')).map((r) => r.key.slice(2)))],
  };
}
export function itemCount(rows: readonly InboxRow[]): number {
  return [...new Map(rows.map((row) => [row.key, row])).values()].reduce(
    (n, row) => n + (row.key.startsWith('g:') ? Math.max(1, row.item.group_count) : 1),
    0,
  );
}
export function groupLabel(item: InboxItem): string | undefined {
  return item.group_count > 1 ? `${String(item.group_count)} items` : undefined;
}
export function foldedLabel(item: InboxItem): string | undefined {
  return item.folded_count > 0 ? `+${String(item.folded_count)} more` : undefined;
}
export function overflowLabel(item: InboxItem): string {
  const type = item.type_id.split('.').slice(1).join('.').replaceAll('_', ' ');
  const noun =
    type === 'mention'
      ? item.folded_count === 1
        ? 'mention'
        : 'mentions'
      : type === 'reply'
        ? item.folded_count === 1
          ? 'reply'
          : 'replies'
        : `${type || 'other'} notifications`;
  return `${String(item.folded_count)} more ${noun}`;
}
