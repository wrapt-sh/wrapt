import { toApiError } from '@wrapt/api-client/query';
import { Button, Input } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import {
  GitBranch,
  GitMerge,
  GitPullRequest,
  GitPullRequestClosed,
  GitPullRequestDraft,
} from 'lucide-react';
import { Fragment, useId, type ComponentType } from 'react';
import { LINK_ROW, LinkRowText } from '@/shell/sdk';
import { codeLinksQuery, linkCode, unlinkCode } from '../api';
import { useTaskCommand } from '../hooks/use-task-command';
import type { CodeLink } from '../types';
import { RemoveLink } from './RemoveLink';
import { TaskLoading } from './TaskLoading';

type PullState = 'draft' | 'open' | 'merged' | 'closed';
const PULL_STATES: Record<
  PullState,
  { label: string; icon: ComponentType<{ className?: string }>; tone: string }
> = {
  draft: { label: 'Draft', icon: GitPullRequestDraft, tone: 'text-fg-3' },
  open: { label: 'Open', icon: GitPullRequest, tone: 'text-good-ink' },
  merged: { label: 'Merged', icon: GitMerge, tone: 'text-accent-ink' },
  closed: { label: 'Closed', icon: GitPullRequestClosed, tone: 'text-bad-ink' },
};
const pullState = (state: CodeLink['state']): PullState =>
  state === 'draft' || state === 'merged' || state === 'closed' ? state : 'open';

/** The inline message for a failed link, or undefined when there is nothing to say. */
export function linkErrorMessage(error: unknown): string | undefined {
  if (!error) return undefined;
  const api = toApiError(error);
  if (api.status === 503) return 'GitHub is unavailable. Try again shortly.';
  const code = api.problem?.errors?.find((e) => e.pointer === '/url')?.code;
  if (code === 'invalid_url') return 'That is not a GitHub pull request URL.';
  if (code === 'pull_request_not_found')
    return 'The Wrapt GitHub App cannot see that pull request.';
  return api.problem?.detail ?? api.message;
}

/** Branches that have a pull request on the same head show as the pull request only. */
export function visibleLinks(links: readonly CodeLink[]): {
  pulls: CodeLink[];
  branches: CodeLink[];
} {
  const pulls = links.filter((link) => link.kind === 'pr');
  const heads = new Set(
    pulls.flatMap((pull) => (pull.branch ? [`${pull.repository.full_name}:${pull.branch}`] : [])),
  );
  const branches = links.filter(
    (link) =>
      link.kind === 'branch' && !heads.has(`${link.repository.full_name}:${link.branch ?? ''}`),
  );
  return { pulls, branches };
}

/** The URL field: the Links "+" menu opens it, and the panel keeps its text. */
export interface LinkField {
  /** The URL as typed; `null` while the field is closed. */
  url: string | null;
  onUrlChange: (url: string | null) => void;
}

/** The task's pull requests and branches as rows of the rail's Links; nothing without one. */
export function TaskPullRequests({ taskKey, field }: { taskKey: string; field: LinkField }) {
  const query = useQuery(codeLinksQuery(taskKey));
  const command = useTaskCommand();
  const unlink = useTaskCommand();
  return (
    <>
      {query.isPending && <TaskLoading label="Loading pull requests" />}
      {query.error && (
        <p role="alert" className="text-sm text-bad-ink">
          {query.error.message}
          <Button
            size="sm"
            onClick={() => {
              void query.refetch();
            }}
          >
            Retry pull requests
          </Button>
        </p>
      )}
      {query.data && (
        <TaskPullRequestsView
          links={query.data}
          disabled={command.disabled || unlink.disabled}
          busy={command.isPending}
          error={linkErrorMessage(command.error)}
          field={field}
          onLink={(url, done) => {
            command.execute((key) => linkCode(taskKey, { url }, key), done);
          }}
          onDismissError={() => {
            command.reset();
          }}
          onUnlink={(link) => {
            unlink.execute((key) => unlinkCode(taskKey, link.id, key));
          }}
        />
      )}
      {unlink.detail && (
        <p role="alert" className="text-sm text-bad-ink">
          {unlink.detail}
        </p>
      )}
    </>
  );
}

/** Focus the field when it opens: the user just asked for it. */
const focusOnMount = (node: HTMLInputElement | null) => {
  node?.focus();
};

export function TaskPullRequestsView({
  links,
  disabled,
  busy = false,
  error,
  field,
  onLink,
  onDismissError,
  onUnlink,
}: {
  links: readonly CodeLink[];
  disabled: boolean;
  busy?: boolean;
  error?: string | undefined;
  field: LinkField;
  /** Called with the typed URL; `done` closes the field once the link succeeded. */
  onLink: (url: string, done: () => void) => void;
  onDismissError?: () => void;
  onUnlink: (link: CodeLink) => void;
}) {
  const { pulls, branches } = visibleLinks(links);
  const errorId = useId();
  const { url, onUrlChange } = field;
  const close = () => {
    onUrlChange(null);
    onDismissError?.();
  };
  return (
    <>
      {pulls.length + branches.length > 0 && (
        <ul className="flex flex-col gap-px">
          {pulls.map((link) => (
            <PullRow key={link.id} link={link} disabled={disabled} onUnlink={onUnlink} />
          ))}
          {branches.map((link) => (
            <BranchRow key={link.id} link={link} disabled={disabled} onUnlink={onUnlink} />
          ))}
        </ul>
      )}
      {url !== null && (
        <div className="flex flex-col gap-1 py-1">
          <Input
            ref={focusOnMount}
            aria-label="Pull request URL"
            placeholder="https://github.com/acme-example/app/pull/42"
            value={url}
            disabled={busy}
            aria-invalid={error ? true : undefined}
            aria-describedby={error ? errorId : undefined}
            onChange={(event) => {
              onUrlChange(event.target.value);
            }}
            onKeyDown={(event) => {
              if (event.key === 'Escape') {
                event.preventDefault();
                event.stopPropagation();
                close();
              } else if (event.key === 'Enter') {
                event.preventDefault();
                if (url.trim()) onLink(url.trim(), close);
              }
            }}
          />
          {error && (
            <p id={errorId} role="alert" className="text-sm text-bad-ink">
              {error}
            </p>
          )}
        </div>
      )}
    </>
  );
}

function PullRow({
  link,
  disabled,
  onUnlink,
}: {
  link: CodeLink;
  disabled: boolean;
  onUnlink: (link: CodeLink) => void;
}) {
  const state = PULL_STATES[pullState(link.state)];
  const name = `${link.repository.full_name}#${String(link.number ?? '')}`;
  const author = link.author.user?.name ?? link.author.login;
  // The state first: it stays in view when a long repository name is cut.
  const meta = [
    state.label,
    name,
    ...(link.closing ? [] : ['Related']),
    ...(author ? [author] : []),
  ];
  return (
    <li className="group relative">
      <a
        href={link.url}
        target="_blank"
        rel="noreferrer"
        title={meta.join(' · ')}
        className={LINK_ROW}
      >
        <LinkRowText
          icon={<state.icon className={`size-3.5 ${state.tone}`} aria-hidden="true" />}
          meta={meta.map((part, index) => (
            <Fragment key={part}>
              {index > 0 && ' · '}
              <span>{part}</span>
            </Fragment>
          ))}
          title={link.title ?? 'Untitled pull request'}
        />
      </a>
      <RemoveLink
        label={`Unlink ${name}`}
        disabled={disabled}
        onClick={() => {
          onUnlink(link);
        }}
      />
    </li>
  );
}

function BranchRow({
  link,
  disabled,
  onUnlink,
}: {
  link: CodeLink;
  disabled: boolean;
  onUnlink: (link: CodeLink) => void;
}) {
  const branch = link.branch ?? '';
  return (
    <li className="group relative">
      <a href={link.url} target="_blank" rel="noreferrer" title={branch} className={LINK_ROW}>
        <LinkRowText
          icon={<GitBranch className="size-3.5" aria-hidden="true" />}
          meta={`Branch · ${link.repository.full_name}`}
          title={<span className="font-mono text-sm">{branch}</span>}
        />
      </a>
      <RemoveLink
        label={`Unlink ${link.repository.full_name}:${branch}`}
        disabled={disabled}
        onClick={() => {
          onUnlink(link);
        }}
      />
    </li>
  );
}
