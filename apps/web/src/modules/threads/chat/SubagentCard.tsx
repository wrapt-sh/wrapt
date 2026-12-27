import { Icon } from '@wrapt/ui';
import { Bot, ChevronRight } from 'lucide-react';
import { SubagentGlyph } from '../components/SubagentGlyph';
import { subagentDuration, subagentLine, useSubagentNav } from '../components/subagent-state';
import { ApprovalCard } from './ApprovalCard';
import { Gutter, MsgShell } from './parts';
import type { SubagentRow } from './timeline';

/**
 * A subagent in the chat that started it (mockup `.th-subcard`): the bot, its kind and title, its
 * state, and a chevron; the header opens the subagent view. A pending approval it asked is answered
 * here, with the same card as the main agent's.
 */
export function SubagentCard({
  row,
  threadKey,
  canAnswer,
}: {
  row: SubagentRow;
  threadKey: string;
  canAnswer: boolean;
}) {
  const { open } = useSubagentNav(threadKey);
  const pending = row.approvals.filter((a) => a.status === 'pending');
  return (
    <MsgShell lead={<Gutter />}>
      <div
        data-slot="subagent-card"
        data-state={row.state}
        className="overflow-hidden rounded-[9px] border border-line bg-surface"
      >
        <button
          type="button"
          title="Open the subagent"
          onClick={() => {
            open(row.callId);
          }}
          className="flex w-full items-center gap-2 px-2.5 py-1.75 text-left text-[12.5px] text-fg hover:bg-hover"
        >
          <Icon icon={Bot} size={14} className="flex-none text-fg-2" />
          <span className="rounded-sm bg-sunken px-1.5 py-px text-[10.5px] whitespace-nowrap text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]">
            {row.subagentKind}
          </span>
          <span className="min-w-0 flex-1 truncate font-medium">{row.title}</span>
          <span className="text-xs whitespace-nowrap text-fg-3">
            {subagentLine(row.state, subagentDuration(row.startedAt, row.finishedAt))}
          </span>
          <SubagentGlyph status={row.state} />
          <Icon icon={ChevronRight} size={13} className="flex-none text-fg-3" />
        </button>
        {pending.length > 0 ? (
          // The approval card keeps its message gutter in the chat; inside this card it fills the width.
          <div className="flex flex-col gap-2 px-2 pb-2 [&>div>[aria-hidden=true]:first-child]:hidden">
            {pending.map((approval) => (
              <ApprovalCard
                key={approval.id}
                row={approval}
                threadKey={threadKey}
                canAnswer={canAnswer}
              />
            ))}
          </div>
        ) : null}
      </div>
    </MsgShell>
  );
}
