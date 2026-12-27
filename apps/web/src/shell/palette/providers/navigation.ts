import type { NavModel } from '../../nav/model';
import { matchLocal } from '../match';
import type { PaletteItem } from '../types';

/** All "Go to" rows: Home, Inbox, every top item, and every tab ("Go to Threads › Loops"). */
export function navigationRows(nav: NavModel): PaletteItem[] {
  const row = (id: string, title: string, to: string): PaletteItem => ({
    id: `nav:${id}`,
    kind: 'nav',
    title,
    href: to as `/${string}`,
  });
  const rows: PaletteItem[] = [];
  for (const item of nav.top) {
    rows.push(row(`top:${item.id}`, `Go to ${item.label}`, item.to));
    if (item.id === 'home') rows.push(row('inbox', 'Go to Inbox', '/inbox'));
  }
  for (const top of nav.top) {
    for (const tab of nav.groups[top.id] ?? []) {
      rows.push(row(`tab:${top.id}:${tab.id}`, `Go to ${top.label} › ${tab.label}`, tab.to));
    }
  }
  return rows;
}

/** Empty query: all of them; otherwise those matching by the local rule. */
export function filterNavigation(rows: readonly PaletteItem[], text: string): PaletteItem[] {
  const query = text.trim();
  if (query === '') return [...rows];
  const out: PaletteItem[] = [];
  for (const r of rows) {
    const match = matchLocal(r.title, query);
    if (match) out.push(match.ranges.length > 0 ? { ...r, highlights: match.ranges } : r);
  }
  return out;
}
