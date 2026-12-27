import { Pill, type PillVariant } from '@wrapt/ui';
import type { LoopStatus } from '../types';

const LOOP: Record<LoopStatus, { variant: PillVariant; label: string }> = {
  active: { variant: 'run', label: 'Active' },
  paused: { variant: 'idle', label: 'Paused' },
  draft: { variant: 'draft', label: 'Draft' },
  archived: { variant: 'done', label: 'Archived' },
};

/** The loop's status as the mockup's `loopPill`. */
export function LoopStatusPill({ status }: { status: LoopStatus }) {
  const { variant, label } = LOOP[status];
  return <Pill variant={variant}>{label}</Pill>;
}
