import { Pill } from '@wrapt/ui';
import { runStatusLabel } from '../format';
import type { RunStatus } from '../types';

const DOT = { good: 'bg-good', bad: 'bg-bad' } as const;

/**
 * A run's status as the mockup's `runPill`: Done and Failed carry a good or bad dot, Needs review
 * is the accent pill, Running shows a spinner; Queued, Skipped, Test, Cancelled and Timed out are
 * plain.
 */
export function RunPill({ status }: { status: RunStatus }) {
  const label = runStatusLabel(status);
  if (status === 'needs_review') return <Pill variant="accent">{label}</Pill>;
  if (status === 'running') {
    return (
      <Pill variant="neutral">
        <span
          aria-hidden="true"
          className="size-2.5 animate-spin rounded-full border-[1.5px] border-line-2 border-t-fg-2 motion-reduce:animate-none"
        />
        {label}
      </Pill>
    );
  }
  const dot =
    status === 'succeeded'
      ? DOT.good
      : status === 'failed' || status === 'timed_out'
        ? DOT.bad
        : undefined;
  return (
    <Pill variant="neutral">
      {dot ? <span aria-hidden="true" className={`size-1.5 rounded-full ${dot}`} /> : null}
      {label}
    </Pill>
  );
}
