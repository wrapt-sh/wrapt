import { cn, Icon } from '@wrapt/ui';
import { Bot, ChevronDown } from 'lucide-react';
import type { ThreadSummary } from '../types';
import { SubagentGlyph } from './SubagentGlyph';
import { sortedSubagents, subagentCount, useSubagentFold } from './subagent-state';

/*
 * The subagents nested under a thread in the list (mockup `.th-subs`). The list row (TC2) puts
 * the count and the chevron on the thread's own row and this group under it.
 */

type Thread = Pick<ThreadSummary, 'key' | 'title' | 'status' | 'subagents' | 'subagent_count'>;

/** The count badge (`.th-n`): shown on the thread's row while its subagents are folded. */
export function SubagentCount({ thread, className }: { thread: Thread; className?: string }) {
  const { folded } = useSubagentFold(thread);
  const count = subagentCount(thread);
  if (count === 0 || !folded) return null;
  return (
    <span
      title={`${String(count)} subagents`}
      className={cn('text-xs text-fg-3 tabular-nums', className)}
    >
      {count}
    </span>
  );
}

/** The fold chevron (`.th-tog`): points down while the subagents show, right while folded. */
export function SubagentFoldToggle({ thread, className }: { thread: Thread; className?: string }) {
  const { folded, toggle } = useSubagentFold(thread);
  const count = subagentCount(thread);
  if (count === 0) return null;
  const verb = folded ? 'Show' : 'Hide';
  return (
    <button
      type="button"
      aria-expanded={!folded}
      aria-label={`${verb} ${String(count)} subagents`}
      title={`${verb} subagents`}
      onClick={(event) => {
        event.stopPropagation();
        toggle();
      }}
      className={cn(
        'grid h-4 w-5 flex-none place-items-center rounded-xs text-fg-2 hover:bg-hover hover:text-fg focus-visible:bg-hover',
        className,
      )}
    >
      <Icon
        icon={ChevronDown}
        size={13}
        className={cn('transition-transform duration-100', folded && '-rotate-90')}
      />
    </button>
  );
}

/**
 * One `.th-sub` button per subagent, oldest first: the bot icon, the title (never the id) and the
 * status glyph. A waiting one is set in bold; the open one has `aria-current`. Nothing while the
 * thread's subagents are folded.
 */
export function SubagentRows({
  thread,
  activeId,
  onOpen,
  className,
}: {
  thread: Thread;
  activeId?: string | undefined;
  onOpen: (id: string) => void;
  className?: string;
}) {
  const { folded } = useSubagentFold(thread);
  const subagents = sortedSubagents(thread);
  if (subagents.length === 0 || folded) return null;
  return (
    <div
      role="group"
      aria-label={`Subagents of ${thread.title}`}
      className={cn(
        'relative mt-0 mr-0 mb-0.5 ml-3.75 flex flex-col gap-px border-l border-line-2 pl-2',
        className,
      )}
    >
      {subagents.map((s) => {
        const on = s.id === activeId;
        const waiting = s.status === 'waiting';
        return (
          <button
            key={s.id}
            type="button"
            title={`${s.kind} subagent: ${s.title}`}
            data-waiting={waiting ? 'true' : undefined}
            {...(on ? { 'aria-current': 'page' as const } : {})}
            onClick={() => {
              onOpen(s.id);
            }}
            className={cn(
              'flex h-6.5 items-center gap-1.75 rounded-md pr-2 pl-1.5 text-left text-[12.5px] text-fg-2 hover:bg-hover hover:text-fg',
              on && 'bg-selected text-fg',
            )}
          >
            <Icon icon={Bot} size={14} className="flex-none text-fg-3" />
            <span className={cn('min-w-0 flex-1 truncate', waiting && 'font-semibold text-fg')}>
              {s.title}
            </span>
            <SubagentGlyph status={s.status} />
          </button>
        );
      })}
    </div>
  );
}
