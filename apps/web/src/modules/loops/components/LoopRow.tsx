import { Icon, Pill } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { Clock, Play } from 'lucide-react';
import {
  classLabel,
  lastRunDot,
  parseTriggerSummary,
  runStatusLabel,
  triggerSummaryText,
} from '../format';
import type { RunStatus } from '../types';
import type { LoopListItem } from '../types';

const DOT = { good: 'bg-good', bad: 'bg-bad', none: 'bg-line-2' } as const;

/** The last-run dot of a row: good, bad on a failure, an empty ring when never run. */
export function LastRunDot({ status }: { status: RunStatus | null | undefined }) {
  const kind = lastRunDot(status);
  const label = status ? `Last run: ${runStatusLabel(status)}` : 'Never run';
  return (
    <span
      role="img"
      aria-label={label}
      title={label}
      className={`size-1.75 shrink-0 rounded-full ${DOT[kind]}`}
    />
  );
}

/**
 * One row of the list (mockup `.li`): the name and, at the right, the pending count or the Paused
 * or Draft pill; below, the trigger, the class and the last-run dot (D6).
 */
export function LoopRow({ item, selected }: { item: LoopListItem; selected: boolean }) {
  const triggers = parseTriggerSummary(item.trigger_summary);
  const manual = triggers.length === 0 || triggers.every((t) => t.kind === 'manual');
  return (
    <Link
      to="/loops/$key"
      params={{ key: item.key }}
      aria-current={selected ? 'page' : undefined}
      data-loop-key={item.key}
      className="group/row flex w-full min-w-0 flex-col gap-1 border-l-2 border-l-transparent px-4 py-2.5 text-left hover:bg-hover aria-[current=page]:bg-selected"
    >
      <span className="flex min-w-0 items-center gap-2">
        <span data-slot="loop-name" className="min-w-0 flex-1 truncate font-medium">
          {item.name}
        </span>
        {item.pending_reviews > 0 ? (
          <Pill variant="accent">{String(item.pending_reviews)}</Pill>
        ) : item.status === 'paused' ? (
          <Pill variant="idle">Paused</Pill>
        ) : item.status === 'draft' ? (
          <Pill variant="draft">Draft</Pill>
        ) : null}
      </span>
      <span className="flex min-w-0 items-center gap-2 text-sm text-fg-3 group-aria-[current=page]/row:text-fg-2">
        <span data-testid={manual ? 'trigger-play' : 'trigger-clock'} className="flex shrink-0">
          <Icon icon={manual ? Play : Clock} size={13} />
        </span>
        <span className="min-w-0 flex-1 truncate">{triggerSummaryText(item.trigger_summary)}</span>
        {item.class ? (
          <Pill className="h-5 gap-[5px] rounded-[5px]">{classLabel(item.class)}</Pill>
        ) : null}
        <LastRunDot status={item.last_run?.status} />
      </span>
    </Link>
  );
}
