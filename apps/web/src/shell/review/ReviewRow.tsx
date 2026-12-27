import { cn, Pill } from '@wrapt/ui';
import { useLinkProps } from '@tanstack/react-router';
import type { CSSProperties, KeyboardEvent, ReactNode } from 'react';
import { EntityChip } from '@/shell/entity/EntityChip';
import { fullTime, relativeTime } from '@/shell/inbox/time';
import type { Proposal } from './api';
import { stateLabels } from './labels';
import { summary } from './model';
import { ProjectIdChip } from '@/shell/inbox/ProjectIdChip';
import { ProposerLabel } from './ProposerLabel';

/** `ProposalDto.project_id` is in the contract; the generated type of the proposal GET lacks it. */
type ProjectProposal = Proposal & { project_id?: string | null };

export function ReviewRow({
  proposal,
  index,
  count,
  selected,
  active,
  onFocus,
  onKeyDown,
  header,
  style,
}: {
  proposal: Proposal;
  index: number;
  count: number;
  selected: boolean;
  active: boolean;
  onFocus: () => void;
  onKeyDown: (event: KeyboardEvent<HTMLAnchorElement>) => void;
  header?: ReactNode;
  style?: CSSProperties | undefined;
}) {
  const linkProps = useLinkProps({
    to: '/inbox/$tab',
    params: { tab: 'review' },
    search: (previous) => ({ ...previous, item: proposal.key }),
    resetScroll: false,
  });
  return (
    <div
      role="listitem"
      data-proposal-key={proposal.key}
      aria-posinset={index + 1}
      aria-setsize={count}
      style={style}
      onFocusCapture={onFocus}
    >
      {header}
      <div
        className={cn(
          'relative flex h-32 flex-col justify-center gap-1.5 border-b border-line px-3 py-2 text-md hover:bg-hover focus-within:bg-hover',
          selected && 'bg-selected shadow-[inset_3px_0_0_var(--color-accent)]',
        )}
      >
        <div className="flex items-center justify-between gap-2">
          {proposal.target_ref ? (
            <span className="relative z-10 min-w-0">
              <EntityChip refId={proposal.target_ref} />
            </span>
          ) : (
            <span className="truncate text-sm text-fg-2">New entity · {proposal.kind}</span>
          )}
          <time
            className="shrink-0 text-xs text-fg-3"
            dateTime={proposal.created_at}
            title={fullTime(proposal.created_at)}
          >
            {relativeTime(proposal.created_at)}
          </time>
        </div>
        <a
          {...linkProps}
          href={linkProps.href}
          data-review-link=""
          aria-label={`Open ${proposal.key}: ${summary(proposal)}`}
          aria-current={selected ? 'true' : undefined}
          tabIndex={active ? 0 : -1}
          onKeyDown={onKeyDown}
          className="truncate font-medium outline-none after:absolute after:inset-0 after:rounded-sm focus-visible:after:outline-2 focus-visible:after:-outline-offset-2 focus-visible:after:outline-accent"
        >
          {summary(proposal)}
        </a>
        <div className="flex min-w-0 items-center justify-between gap-2 text-sm text-fg-2">
          <span className="flex min-w-0 items-center">
            {(proposal as ProjectProposal).project_id ? (
              <ProjectIdChip projectId={(proposal as ProjectProposal).project_id as string} />
            ) : null}
            <ProposerLabel actor={proposal.proposer} />
          </span>
          {!proposal.redacted && proposal.confidence != null && (
            <span className="shrink-0 tabular-nums">{Math.round(proposal.confidence * 100)}%</span>
          )}
        </div>
        {(proposal.state !== 'pending' || proposal.stale_at || proposal.decision?.edited) && (
          <div className="flex flex-wrap items-center gap-1">
            {proposal.state !== 'pending' && <Pill>{stateLabels[proposal.state]}</Pill>}
            {proposal.stale_at && <Pill>Stale</Pill>}
            {proposal.decision?.edited && <Pill>Edited</Pill>}
          </div>
        )}
      </div>
    </div>
  );
}
