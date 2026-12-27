import type { PatchRow, Proposal } from './proposals';
import type { ReviewItem } from './types';

/*
 * The pure parts of *Waiting for review* (AG7b D8): which proposals are shown and in what order,
 * the words for values and confidences, and the one rule of the bulk accept.
 */

/** An item of the loop's reviews with the proposal it names, read from the review API. */
export interface Shown {
  item: ReviewItem;
  proposal: Proposal;
}

export const patchRows = (p: Proposal): PatchRow[] =>
  p.diff?.class === 'entity_patch' ? p.diff.rows : [];

export const isPatch = (p: Proposal): boolean => p.diff?.class === 'entity_patch';

/** Field proposals first (the table), then the cards, each in the API's order (newest first). */
export function orderShown(shown: readonly Shown[]): Shown[] {
  return [
    ...shown.filter((s) => isPatch(s.proposal)),
    ...shown.filter((s) => !isPatch(s.proposal)),
  ];
}

/** "64%"; a dash without a confidence. */
export function confidenceText(confidence: number | null | undefined): string {
  return typeof confidence === 'number' ? `${String(Math.round(confidence * 100))}%` : '–';
}

/** A row's confidence, else the proposal's. */
export const rowConfidence = (row: PatchRow, proposal: Proposal): number | null | undefined =>
  row.confidence ?? proposal.confidence;

/** A value of any shape as the table's text. */
export function valueText(value: unknown): string {
  if (value === null || value === undefined) return '–';
  if (typeof value === 'string') return value;
  if (typeof value === 'number') return String(value);
  if (typeof value === 'boolean') return value ? 'Yes' : 'No';
  if (Array.isArray(value)) return value.map(valueText).join(', ');
  return JSON.stringify(value);
}

/** The refs a Markdown text mentions as `[[ref]]` or `[[ref|label]]`, once each. */
export function mentionedRefs(text: string | null | undefined): string[] {
  if (!text) return [];
  const refs = new Set<string>();
  for (const match of text.matchAll(/\[\[([^\]|]+)(?:\|[^\]]*)?\]\]/g)) {
    const ref = (match[1] ?? '').trim();
    if (ref) refs.add(ref);
  }
  return [...refs];
}

/**
 * What *Accept all like this* (`⇧A`) takes (PRD-05 §6 "one loop, one field"): the visible
 * field proposals whose every row is the selected proposal's one field and whose every
 * confidence is at or above the loop's `min_confidence`. Nothing when the selected proposal is not
 * itself such a proposal (two fields, mixed confidences, below the threshold, a card) or the loop
 * has no threshold. Never a card, so never an outbound post.
 */
export function bulkAcceptable(
  selected: Shown,
  shown: readonly Shown[],
  minConfidence: number | null | undefined,
): Shown[] {
  if (typeof minConfidence !== 'number') return [];
  const rows = patchRows(selected.proposal);
  const field = rows[0]?.field;
  if (field === undefined || rows.some((r) => r.field !== field)) return [];
  const qualifies = (s: Shown): boolean => {
    const own = patchRows(s.proposal);
    return (
      own.length > 0 &&
      own.every((r) => {
        const c = rowConfidence(r, s.proposal);
        return r.field === field && typeof c === 'number' && c >= minConfidence;
      })
    );
  };
  if (!qualifies(selected)) return [];
  return shown.filter(qualifies);
}

/** The toast after a decision, in the mockup's words and without a key (rule 6). */
export function decisionText(proposal: Proposal, action: 'approve' | 'reject'): string {
  const diff = proposal.diff;
  if (diff?.class === 'entity_patch') {
    const fields = [...new Set(diff.rows.map((r) => r.label))].join(', ');
    return action === 'approve' ? `${fields} updated` : `${fields} kept as is`;
  }
  if (diff?.class === 'outbound_action') {
    return action === 'approve'
      ? `${diff.channel} post approved`
      : `${diff.channel} draft discarded`;
  }
  return action === 'approve' ? 'Change accepted' : 'Draft discarded';
}
