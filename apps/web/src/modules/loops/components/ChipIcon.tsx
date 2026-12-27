import { Icon } from '@wrapt/ui';
import {
  Circle,
  CircleCheck,
  CircleDot,
  CircleX,
  LoaderCircle,
  Repeat,
  type LucideIcon,
} from 'lucide-react';
import type { ChipIconProps } from '@/shell/sdk';
import type { RunStatus } from '../types';

const LOOP_STATUSES: readonly string[] = ['draft', 'active', 'paused', 'archived'];

const RUN_GLYPH: Record<RunStatus, { icon: LucideIcon; tone: string; spin?: boolean }> = {
  queued: { icon: Circle, tone: 'text-fg-3' },
  running: { icon: LoaderCircle, tone: 'text-accent-ink', spin: true },
  succeeded: { icon: CircleCheck, tone: 'text-good-ink' },
  needs_review: { icon: CircleDot, tone: 'text-accent-ink' },
  failed: { icon: CircleX, tone: 'text-bad-ink' },
  timed_out: { icon: CircleX, tone: 'text-bad-ink' },
  skipped: { icon: Circle, tone: 'text-fg-3' },
  cancelled: { icon: Circle, tone: 'text-fg-3' },
  test: { icon: Circle, tone: 'text-fg-3' },
};

const LOOP_TONE: Record<string, string> = {
  active: 'text-good-ink',
  paused: 'text-warn-ink',
  draft: 'text-fg-3',
  archived: 'text-fg-3',
};

/**
 * The chip's glyph. A loop shows the loop glyph toned by its status (active green, paused amber,
 * draft and archived grey); a run shows its result: a ticked circle, a crossed one for a failure,
 * a dotted one for a result waiting for review, a spinner while it runs.
 */
export function LoopChipIcon({ status }: ChipIconProps) {
  if (status !== null && LOOP_STATUSES.includes(status)) {
    return (
      <span data-status={status} className={`inline-flex ${LOOP_TONE[status] ?? 'text-fg-3'}`}>
        <Icon icon={Repeat} size={12} />
      </span>
    );
  }
  const run = status === null ? undefined : RUN_GLYPH[status as RunStatus];
  if (!run) {
    return (
      <span className="inline-flex text-fg-3">
        <Icon icon={Repeat} size={12} />
      </span>
    );
  }
  return (
    <span data-status={status} className={`inline-flex ${run.tone}`}>
      <Icon
        icon={run.icon}
        size={12}
        className={run.spin ? 'animate-spin motion-reduce:animate-none' : undefined}
      />
    </span>
  );
}
