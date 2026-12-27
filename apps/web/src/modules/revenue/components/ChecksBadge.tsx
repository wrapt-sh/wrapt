import { Pill } from '@wrapt/ui';
import { checksBadge } from '../format';
import type { RevenueStatus } from '../types';

/** The checks badge (PRD-09 section 6): yellow when the checks fail or the data is over 60 min old. */
export function ChecksBadge({ status, now }: { status: RevenueStatus; now: number }) {
  const badge = checksBadge(status, now);
  return (
    <Pill variant={badge.tone === 'warn' ? 'idle' : 'ship'} data-tone={badge.tone}>
      {badge.label}
    </Pill>
  );
}
