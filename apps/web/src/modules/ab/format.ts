import type { DecisionOutcome, Experiment, ExperimentStatus, ExperimentSummary } from './types';

/** The mockup's `signed`: a plus or a true minus, one decimal by default. */
export const signedPct = (v: number, digits = 1): string =>
  `${v >= 0 ? '+' : '−'}${Math.abs(v * 100).toFixed(digits)}%`;

export const pct = (v: number, digits = 1): string => `${(v * 100).toFixed(digits)}%`;

const NF = new Intl.NumberFormat('en-US', { maximumFractionDigits: 0 });
export const fmtN = (n: number): string => NF.format(Math.round(n));

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];

/** "Oct 6" for an instant (UTC, like the mockup's `fmtDate`). */
export function fmtDate(iso: string | null | undefined): string {
  if (!iso) return '';
  const d = new Date(iso);
  return `${MONTHS[d.getUTCMonth()] ?? ''} ${String(d.getUTCDate())}`;
}

/** "Oct 6, 2026". */
export function fmtDay(iso: string | null | undefined): string {
  if (!iso) return '';
  return `${fmtDate(iso)}, ${String(new Date(iso).getUTCFullYear())}`;
}

export type PillKind = 'run' | 'draft' | 'idle' | 'done' | 'ship' | 'keep' | 'neutral';

/**
 * The status pill of a row or header (mockup `expPill`). The API has more states than the
 * mockup's three: a test in review, a stopped one and an archived one get their own words; a
 * decided test shows its outcome.
 */
export function statusPill(
  status: ExperimentStatus,
  decision: DecisionOutcome | null | undefined,
  variantKey?: string | null,
): { kind: PillKind; label: string } {
  switch (status) {
    case 'running':
      return { kind: 'run', label: 'Running' };
    case 'draft':
      return { kind: 'draft', label: 'Draft' };
    case 'review':
      return { kind: 'idle', label: 'In review' };
    case 'stopped':
      return { kind: 'done', label: 'Stopped' };
    case 'archived':
      return { kind: 'neutral', label: 'Archived' };
    case 'decided':
      if (decision === 'ship')
        return { kind: 'ship', label: variantKey ? `Shipped ${variantKey}` : 'Shipped' };
      if (decision === 'iterate') return { kind: 'keep', label: 'Iterating' };
      return { kind: 'keep', label: 'Rolled back' };
  }
}

/** Which tab a status belongs to (the API's `view`: drafts hold draft and review). */
export const tabOf = (status: ExperimentStatus): 'running' | 'drafts' | 'past' =>
  status === 'running' ? 'running' : status === 'draft' || status === 'review' ? 'drafts' : 'past';

export const GRADE_LABEL = { interim: 'Interim', decision_grade: 'Decision-grade' } as const;

/**
 * The decision object of a full experiment, if there is one. The entity ledger merges registry
 * rows (`decision_outcome`, a string) over the full record, so one value can carry both keys:
 * the object, when present, is the richer source and must win over the row's string.
 */
const decisionObject = (e: ExperimentSummary | Experiment) => {
  const d = (e as Experiment).decision;
  return d !== null && d !== undefined && typeof d === 'object' ? d : undefined;
};

/** The outcome of a row (a string) or of the full experiment (the decision object). */
export function outcomeOf(e: ExperimentSummary | Experiment): DecisionOutcome | undefined {
  const obj = decisionObject(e);
  if (obj) return obj.outcome;
  return 'decision_outcome' in e ? (e.decision_outcome ?? undefined) : undefined;
}

/** The variant a decision shipped, only known from the full experiment's decision object. */
export const shippedVariant = (e: ExperimentSummary | Experiment): string | undefined =>
  decisionObject(e)?.variant_key ?? undefined;
