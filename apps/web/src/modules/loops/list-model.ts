import type { LoopListItem } from './types';

/*
 * The list of loops as the mockup groups it (AG7b D6): Waiting for review, Active, Paused, then
 * Drafts (PRD-05 FR-01; the mockup has none). Archived loops are not listed. Pure.
 */

export type LoopGroupId = 'review' | 'active' | 'paused' | 'draft';

export interface LoopGroup {
  id: LoopGroupId;
  label: string;
  items: LoopListItem[];
}

const GROUPS: readonly { id: LoopGroupId; label: string }[] = [
  { id: 'review', label: 'Waiting for review' },
  { id: 'active', label: 'Active' },
  { id: 'paused', label: 'Paused' },
  { id: 'draft', label: 'Drafts' },
];

function groupOf(item: LoopListItem): LoopGroupId | undefined {
  if (item.status === 'archived') return undefined;
  if (item.status === 'draft') return 'draft';
  if (item.pending_reviews > 0) return 'review';
  return item.status === 'paused' ? 'paused' : 'active';
}

/** The non-empty groups in the mockup's order; rows keep the API's order. */
export function groupLoops(items: readonly LoopListItem[]): LoopGroup[] {
  const buckets = new Map<LoopGroupId, LoopListItem[]>();
  for (const item of items) {
    const id = groupOf(item);
    if (id === undefined) continue;
    buckets.set(id, [...(buckets.get(id) ?? []), item]);
  }
  return GROUPS.flatMap(({ id, label }) => {
    const rows = buckets.get(id);
    return rows ? [{ id, label, items: rows }] : [];
  });
}

/** `/loops` hands over to this loop: the first of the first group. */
export function firstLoopKey(groups: readonly LoopGroup[]): string | undefined {
  return groups[0]?.items[0]?.key;
}

/** Every key in list order, for `j` and `k`. */
export const listKeys = (groups: readonly LoopGroup[]): string[] =>
  groups.flatMap((g) => g.items.map((i) => i.key));

const plural = (n: number, one: string, many: string): string =>
  `${String(n)} ${n === 1 ? one : many}`;

/** The view bar's subtitle on the Loops tab (D13): the results waiting for review, if any. */
export function loopsSubtitle(items: readonly LoopListItem[]): string {
  const review = items
    .filter((i) => i.status !== 'archived')
    .reduce((sum, i) => sum + i.pending_reviews, 0);
  return review > 0 ? `${plural(review, 'result', 'results')} waiting for review` : '';
}
