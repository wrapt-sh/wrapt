import { Button, Icon, Popover, PopoverContent, PopoverTrigger } from '@wrapt/ui';
import {
  Check,
  Clock,
  GitBranch,
  GitMerge,
  GitPullRequest,
  GitPullRequestClosed,
  type LucideIcon,
  X,
} from 'lucide-react';
import type { ReactNode } from 'react';
import {
  checksLine,
  orderPullRequests,
  pullRequestState,
  type ChecksMark,
  type PullRequestState,
} from '../pr-chip';
import type { PrLinkView } from '../types';
import { CHIP } from './HeaderChips';

/**
 * The state's words, icon and icon colour (mockup `PR_STATE` and `.pr-* svg`). Open keeps the
 * pill's own colour.
 */
const STATES: Record<PullRequestState, { label: string; icon: LucideIcon; tone: string }> = {
  draft: { label: 'Draft', icon: GitPullRequest, tone: 'text-fg-3' },
  open: { label: 'Open', icon: GitPullRequest, tone: '' },
  failed: { label: 'Checks failed', icon: GitPullRequest, tone: 'text-bad' },
  pending: { label: 'Checks running', icon: GitPullRequest, tone: 'text-warn-ink' },
  ready: { label: 'Ready to merge', icon: GitPullRequest, tone: 'text-good' },
  merged: { label: 'Merged', icon: GitMerge, tone: 'text-pr-merged' },
  closed: { label: 'Closed', icon: GitPullRequestClosed, tone: 'text-bad' },
};

const CHECK_ICON: Record<ChecksMark, LucideIcon> = {
  failed: X,
  passed: Check,
  pending: Clock,
};

export interface PrChipProps {
  pullRequests: readonly PrLinkView[];
  /** The thread's repositories: their base branch names a pull request's base until GitHub did. */
  repos: readonly { repo: string; base_branch: string }[];
}

function Entry({
  pr,
  title,
  base,
  last,
}: {
  pr: PrLinkView;
  title: string;
  base: string | undefined;
  last: boolean;
}): ReactNode {
  const state = pullRequestState(pr);
  const { label, icon, tone } = STATES[state];
  const checks = checksLine(pr);
  return (
    <section aria-label={title} className="flex flex-col gap-px">
      <div className="flex items-center gap-2.25 px-2.25 pt-2 pb-1.5">
        <Icon icon={icon} className={tone} />
        <span className="flex min-w-0 flex-col gap-px">
          <b className="font-semibold">{title}</b>
          <span className="text-sm text-fg-2">{label}</span>
        </span>
      </div>
      {checks ? (
        <div className="flex items-center gap-2 px-2.25 py-1 text-[12.5px] text-fg-2">
          <Icon icon={CHECK_ICON[checks.mark]} size={14} className={`flex-none ${tone}`} />
          <span className="min-w-0 flex-1">{checks.text}</span>
        </div>
      ) : null}
      {pr.head_branch ? (
        <div className="flex items-center gap-2 px-2.25 py-1 text-[12.5px] text-fg-2">
          <Icon icon={GitBranch} size={14} className="flex-none" />
          <span className="min-w-0 flex-1 truncate font-mono">
            {pr.head_branch}
            {base ? ` → ${base}` : ''}
          </span>
        </div>
      ) : null}
      <div
        className={
          last
            ? 'mt-1 -mx-1.25 -mb-1.25 flex justify-end border-t border-line px-3.5 pt-2 pb-2.25'
            : 'flex justify-end px-2.25 pt-2 pb-1'
        }
      >
        <Button
          size="sm"
          nativeButton={false}
          // eslint-disable-next-line jsx-a11y/anchor-has-content -- the Button renders the children
          render={<a href={pr.url} target="_blank" rel="noreferrer" />}
        >
          Open on GitHub
        </Button>
      </div>
    </section>
  );
}

/**
 * The header chip for a thread's pull requests (mockup `prChip`): the most relevant pull request's
 * state and number, opening a popover that lists every linked pull request. Renders nothing
 * without pull requests.
 */
export function PrChip({ pullRequests, repos }: PrChipProps): ReactNode {
  const ordered = orderPullRequests(pullRequests);
  const [top] = ordered;
  if (!top) return null;
  const state = pullRequestState(top);
  const { label, icon, tone } = STATES[state];
  // D6: "Ready to merge" means checks only (reviews and branch protection are not read).
  const tip = `Pull request #${String(top.number)}: ${label}${state === 'ready' ? ' · Checks passed' : ''}`;
  const manyRepos = new Set(ordered.map((pr) => pr.repo)).size > 1;
  return (
    <Popover>
      <PopoverTrigger
        render={
          <button
            type="button"
            title={tip}
            aria-label={tip}
            aria-haspopup="dialog"
            className={`${CHIP} flex-none cursor-pointer data-popup-open:bg-hover data-popup-open:text-fg`}
          />
        }
      >
        <Icon icon={icon} size={12} className={`flex-none ${tone}`} />
        <span className="truncate">#{top.number}</span>
      </PopoverTrigger>
      <PopoverContent
        side="bottom"
        align="end"
        aria-label={ordered.length === 1 ? `Pull request #${String(top.number)}` : 'Pull requests'}
        // Mockup `.thp`: at most min(560px, 70vh) tall, scrolling a long list.
        className="max-h-[min(560px,70vh)] w-72.5 gap-px overflow-y-auto p-1.25"
      >
        {ordered.map((pr, index) => (
          <div key={pr.id} className="flex flex-col gap-px">
            {index > 0 ? <div role="separator" className="-mx-1.25 my-1 h-px bg-line" /> : null}
            <Entry
              pr={pr}
              title={
                manyRepos
                  ? `${pr.repo} #${String(pr.number)}`
                  : `Pull request #${String(pr.number)}`
              }
              base={pr.base_ref ?? repos.find((r) => r.repo === pr.repo)?.base_branch}
              last={index === ordered.length - 1}
            />
          </div>
        ))}
      </PopoverContent>
    </Popover>
  );
}
