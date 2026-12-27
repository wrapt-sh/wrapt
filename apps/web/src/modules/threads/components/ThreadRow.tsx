import { AgentMark, cn } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { memo, useEffect } from 'react';
import { PersonAvatar } from '@/shell/sdk';
import { agentName, threadGlyph } from '../format';
import type { ThreadSummary } from '../types';
import { SubagentCount, SubagentFoldToggle, SubagentRows } from './SubagentRows';
import { subagentCount, unfoldSubagents, useSubagentNav } from './subagent-state';
import { ThreadStateGlyph } from './ThreadStateGlyph';

/**
 * A list row (mockup `thRowHTML`, `.th-row`): the agent mark, the title on one truncated line, the
 * starter's avatar (its tooltip is the name) and the status glyph. A row that waits for the person
 * has a bolder title (`.wait`); a done or failed one a quieter title (`.fin`). The row is a link;
 * the open thread carries `aria-current` (the `--selected` tint). Memoised: the list passes the
 * cached summary object and a boolean, so a change of the open thread re-renders two rows.
 *
 * A thread with subagents (TC7, `.has-subs`) nests them under the row (`.th-subs`). Hovering the
 * row turns the agent mark into the fold chevron (`.th-tog`); while folded, the title is followed
 * by their count (`.th-n`). While one of them is open, it carries `aria-current`, not the row.
 */
export const ThreadRow = memo(function ThreadRow({
  thread,
  selected,
  activeSubagent,
}: {
  thread: ThreadSummary;
  selected: boolean;
  /** The subagent of this thread open in the view, if any. */
  activeSubagent?: string | undefined;
}) {
  const { glyph } = threadGlyph(thread);
  const waiting = glyph === 'waiting';
  const ended = thread.status === 'done' || thread.status === 'failed';
  const nested = subagentCount(thread) > 0;
  const on = selected && activeSubagent === undefined;
  const { open } = useSubagentNav(thread.key);
  // A subagent open from a link or a reload shows its thread's rows, as opening one does.
  const key = thread.key;
  useEffect(() => {
    if (activeSubagent !== undefined) unfoldSubagents(key);
  }, [activeSubagent, key]);
  return (
    <>
      <div
        data-slot="thread-row"
        data-subagents={nested ? 'true' : undefined}
        className={cn(
          'group relative rounded-md hover:bg-hover',
          on && 'bg-selected hover:bg-selected',
        )}
      >
        <Link
          to="/threads/$key"
          params={{ key: thread.key }}
          // The Info panel and the list filter are screen-wide (mockup `S.showCtx`, `S.thFilter`):
          // they survive choosing a thread.
          search={(previous) => ({
            mode: previous.mode,
            info: previous.info,
            owner: previous.owner,
            agent: previous.agent,
          })}
          aria-current={on ? 'page' : undefined}
          data-state={waiting ? 'waiting' : ended ? 'ended' : undefined}
          className="flex h-7.5 w-full min-w-0 items-center gap-2 rounded-md px-2 text-left text-[13px] text-fg"
        >
          <AgentMark
            agent={thread.agent}
            label={agentName(thread.agent)}
            size="sm"
            // Below 768 px the mark stays and there is no chevron (mockup `threads.css`).
            className={cn('size-4', nested && 'min-[768px]:group-hover:invisible')}
          />
          <span
            className={`min-w-0 flex-1 truncate ${waiting ? 'font-semibold' : ''} ${ended ? 'text-fg-2' : ''}`}
          >
            {thread.title}
          </span>
          <SubagentCount thread={thread} className="text-[11px]" />
          <PersonAvatar userId={thread.owner_id} className="size-4.5 text-[7.5px]" />
          <ThreadStateGlyph thread={thread} />
        </Link>
        <SubagentFoldToggle
          thread={thread}
          className={cn(
            'absolute top-1.75 left-1.5 hidden bg-hover min-[768px]:group-hover:grid min-[768px]:focus-visible:grid',
            on && 'bg-selected',
          )}
        />
      </div>
      <SubagentRows thread={thread} activeId={activeSubagent} onOpen={open} />
    </>
  );
});
