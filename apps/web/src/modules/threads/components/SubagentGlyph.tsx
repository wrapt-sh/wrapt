import { cn } from '@wrapt/ui';
import type { SubagentStatus } from '../types';
import { GLYPH, SUBAGENT_TIP, type GlyphState } from './subagent-state';

const SHAPE: Record<GlyphState, string> = {
  working:
    'size-[11px] animate-[spin_.8s_linear_infinite] rounded-full border-[1.5px] border-line-2 border-t-fg-2 motion-reduce:animate-none',
  waiting:
    'size-2 rounded-full bg-warn shadow-[0_0_0_3px_color-mix(in_oklab,var(--warn)_28%,transparent)]',
  idle: 'size-2 rounded-full border-[1.5px] border-fg-3 opacity-55',
  failed: 'size-2 rounded-full bg-bad',
};

/**
 * The status glyph of a subagent (mockup `.th-st`): a spinner while it works, a warm dot while it
 * waits for an approval, a hollow dot when it is done or stopped, a red dot when it failed. The
 * tooltip and the accessible name say the state in words.
 */
export function SubagentGlyph({
  status,
  className,
}: {
  status: SubagentStatus;
  className?: string;
}) {
  const tip = SUBAGENT_TIP[status];
  return (
    <span
      role="img"
      aria-label={tip}
      title={tip}
      data-glyph={GLYPH[status]}
      className={cn('grid size-3.5 flex-none place-items-center', className)}
    >
      <span aria-hidden="true" className={SHAPE[GLYPH[status]]} />
    </span>
  );
}
