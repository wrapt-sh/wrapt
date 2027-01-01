import type { Proposal } from './api';
import { classLabels, type ProposalOutcome } from './labels';

export function identifies(p: Proposal, id: string): boolean {
  const normalized = id.toLowerCase();
  return normalized === p.key.toLowerCase() || normalized === p.id.toLowerCase();
}

export interface ReviewViewer {
  id: string;
  role: 'admin' | 'member' | 'guest';
}
const decider = (p: Proposal, viewer: ReviewViewer) =>
  p.op == null &&
  !p.test &&
  p.decided_by !== 'policy' &&
  viewer.role !== 'guest' &&
  (viewer.role === 'admin' || p.reviewers.includes(viewer.id));

export function canDecide(p: Proposal, viewer: ReviewViewer): boolean {
  return p.state === 'pending' && decider(p, viewer);
}
/**
 * Nobody knows whether the operation took effect, as with a send that may have left Gmail (ADR-0110):
 * it is never tried a second time.
 */
export const OUTCOME_UNKNOWN = 'outcome_unknown';
export function canRetry(p: Proposal, viewer: ReviewViewer): boolean {
  return p.state === 'failed' && p.error?.code !== OUTCOME_UNKNOWN && decider(p, viewer);
}
/**
 * The email proposal of the mail lane: its outbound preview is the review card of ADR-0110. The core
 * has no mail, so it shows such a proposal as any other outbound action.
 */
export function isOutreach(p: Proposal): boolean {
  return (
    !__WRAPT_CORE__ &&
    p.kind === 'outreach.send' &&
    p.diff?.class === 'outbound_action' &&
    !p.redacted
  );
}
export function canRevert(p: Proposal, viewer: ReviewViewer, now = Date.now()): boolean {
  return (
    p.op == null &&
    !p.test &&
    viewer.role !== 'guest' &&
    (p.state === 'applied' || p.state === 'auto_applied') &&
    p.class !== 'outbound_action' &&
    p.applied != null &&
    p.error?.code !== OUTCOME_UNKNOWN &&
    now <= Date.parse(p.applied.at) + 30 * 86400_000
  );
}

export function outcomeOf(p: Proposal): ProposalOutcome {
  if (p.op === 'retry') return 'retrying';
  if (p.op === 'revert') return 'reverting';
  if (p.op === 'apply' || p.state === 'approved') return 'applying';
  if (p.state === 'pending' && p.decided_by === 'policy') return 'policy';
  return p.state;
}

export function summary(p: Proposal): string {
  if (!p.redacted) {
    const line = p.rationale_md?.split(/\r?\n/).find((s) => s.trim().length > 0);
    const plain = line
      ?.replace(/^(?:\s*(?:#{1,6}|>|[-+*]|\d+[.)])\s*)+/, '')
      .replace(
        /\[\[([^\]|]+)(?:\|([^\]]+))?\]\]/g,
        (_match: string, ref: string, label: string | undefined) => label ?? ref,
      )
      .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
      .replace(/<[^>]*>/g, '')
      .replace(/[*_`]/g, '')
      .trim();
    if (plain) return plain.length > 120 ? `${plain.slice(0, 119)}…` : plain;
  }
  if (p.target_ref) return `${classLabels[p.class]} on ${p.target_ref}`;
  return `New entity (${p.diff?.class === 'entity_create' ? p.diff.entity_kind : p.kind})`;
}

export function groupBySource(rows: readonly Proposal[]): { source: string; rows: Proposal[] }[] {
  const groups = new Map<string, Proposal[]>();
  for (const row of rows) {
    let group = groups.get(row.source_ref);
    if (!group) {
      group = [];
      groups.set(row.source_ref, group);
    }
    group.push(row);
  }
  return [...groups].map(([source, rows]) => ({ source, rows }));
}
export function matchesLoop(row: Proposal, loop: string): boolean {
  return row.source_ref === loop || row.source_ref.startsWith(`${loop}/`);
}

/** Pages arrive newest first; keep the first copy before applying queue-only filters. */
export function queueRows(rows: readonly Proposal[], loop?: string): Proposal[] {
  const loaded = new Map<string, Proposal>();
  for (const proposal of rows) {
    if (!loaded.has(proposal.key)) loaded.set(proposal.key, proposal);
  }
  return [...loaded.values()].filter(
    (proposal) => !proposal.test && (!loop || matchesLoop(proposal, loop)),
  );
}

export function currentFields(
  current: unknown,
): { version: number; fields: Record<string, unknown> } | undefined {
  if (typeof current !== 'object' || current === null || Array.isArray(current)) return undefined;
  const c = current as Record<string, unknown>;
  if (
    typeof c.version !== 'number' ||
    !Number.isSafeInteger(c.version) ||
    c.version <= 0 ||
    typeof c.fields !== 'object' ||
    c.fields === null ||
    Array.isArray(c.fields)
  )
    return undefined;
  return { version: c.version, fields: c.fields as Record<string, unknown> };
}
