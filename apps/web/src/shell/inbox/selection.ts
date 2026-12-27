import { itemCount, type InboxRow } from './rows';
export function toggle(selection: ReadonlySet<string>, key: string): Set<string> {
  const next = new Set(selection);
  if (next.has(key)) next.delete(key);
  else next.add(key);
  return next;
}
export function selectRange(
  selection: ReadonlySet<string>,
  anchor: string | undefined,
  key: string,
  rows: readonly InboxRow[],
): Set<string> {
  const next = new Set(selection),
    end = rows.findIndex((r) => r.key === key),
    start = rows.findIndex((r) => r.key === anchor);
  if (end < 0) return next;
  if (start < 0) {
    next.add(key);
    return next;
  }
  for (const row of rows.slice(Math.min(start, end), Math.max(start, end) + 1)) next.add(row.key);
  return next;
}
export function selectAll(rows: readonly InboxRow[]): Set<string> {
  return new Set(rows.map((r) => r.key));
}
export function dropMissing(
  selection: ReadonlySet<string>,
  rows: readonly InboxRow[],
): Set<string> {
  const keys = selectAll(rows);
  return new Set([...selection].filter((key) => keys.has(key)));
}
export function checkCap(rows: readonly InboxRow[]): { ok: true } | { ok: false; message: string } {
  return itemCount(rows) > 200 ? { ok: false, message: 'Select at most 200 items' } : { ok: true };
}
export function doneBlocked(rows: readonly InboxRow[]): string | undefined {
  return rows.some(({ item }) => !item.done_allowed && !item.overflow)
    ? 'This kind of item ends when its subject changes'
    : undefined;
}
