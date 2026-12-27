import { Pill } from '@wrapt/ui';
import { statusPill } from '../format';
import type { DecisionOutcome, ExperimentStatus } from '../types';

/** The mockup's `expPill`: Running (green dot), Draft (outlined), and the decided outcomes. */
export function StatusPill({
  status,
  decision,
  variantKey,
}: {
  status: ExperimentStatus;
  decision?: DecisionOutcome | null | undefined;
  variantKey?: string | null | undefined;
}) {
  const { kind, label } = statusPill(status, decision, variantKey);
  return <Pill variant={kind}>{label}</Pill>;
}
