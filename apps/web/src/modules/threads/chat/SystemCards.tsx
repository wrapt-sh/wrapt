import { Button, Icon, Pill } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { AlertTriangle, ExternalLink, GitPullRequest, Globe } from 'lucide-react';
import { useCurrentUser } from '@/shell/sdk';
import { useThreadActions } from '../hooks/use-thread-actions';
import { canManage } from '../permissions';
import type { Thread } from '../types';
import { Gutter, MsgShell } from './parts';
import type { PreviewRow, SystemRow } from './timeline';

const card = 'flex items-center gap-2 rounded-md border border-line bg-surface px-3 py-2 text-sm';

/** A centred note: `driver.switched`, `finished`, `suspended`, and every code this client does not know. */
export function SystemNote({ row }: { row: SystemRow }) {
  return <p className="text-center text-sm text-fg-3">{row.text}</p>;
}

export function PrCard({ row }: { row: SystemRow }) {
  const label = `${row.repo ?? ''}#${String(row.number ?? '')}`;
  return (
    <MsgShell lead={<Gutter />}>
      <div role="group" aria-label={`Pull request ${label}`} className={card}>
        <Icon icon={GitPullRequest} size={14} />
        {row.url ? (
          <a
            href={row.url}
            target="_blank"
            rel="noopener noreferrer"
            className="font-mono text-xs text-fg hover:underline"
          >
            {label}
          </a>
        ) : (
          <span className="font-mono text-xs">{label}</span>
        )}
        <span className="flex-1 text-fg-2">{row.text}</span>
        {row.prState ? (
          <Pill variant={row.prState === 'merged' ? 'ship' : 'neutral'}>
            {row.prState === 'open' ? 'Open' : row.prState === 'merged' ? 'Merged' : 'Closed'}
          </Pill>
        ) : null}
      </div>
    </MsgShell>
  );
}

/**
 * A dev-server preview (AG4). It links to the gateway's open route in a new tab; `noopener` keeps
 * the preview from reaching this page.
 */
export function PreviewCard({ row, threadKey }: { row: PreviewRow; threadKey: string }) {
  const href = `/api/v1/threads/${encodeURIComponent(threadKey)}/previews/${String(row.port)}/open`;
  return (
    <MsgShell lead={<Gutter />}>
      <div role="group" aria-label={`Preview on port ${String(row.port)}`} className={card}>
        <Icon icon={Globe} size={14} />
        <span className="flex-1 text-fg">
          {`Preview on port ${String(row.port)}`}
          {row.process ? <span className="text-fg-3">{` · ${row.process}`}</span> : null}
        </span>
        <Button
          size="sm"
          nativeButton={false}
          // eslint-disable-next-line jsx-a11y/anchor-has-content -- the Button renders the children
          render={<a href={href} target="_blank" rel="noopener noreferrer" />}
        >
          Open preview
          <Icon icon={ExternalLink} size={12} />
        </Button>
      </div>
    </MsgShell>
  );
}

/**
 * A failed setup or thread (THR-FR-13): the text, *Retry* for the owner or an admin, and for a
 * repo the Wrapt GitHub App cannot reach, the link to the admin integrations (section 5.16).
 */
export function ErrorCard({
  text,
  thread,
  failure,
}: {
  text: string;
  thread: Thread;
  failure?: Thread['failure'];
}) {
  const viewer = useCurrentUser();
  const actions = useThreadActions(thread);
  const repoAccess = failure?.class === 'repo_access';
  // A start branch no repository has (threads-composer TC3): the fix is another branch, so the
  // link opens the composer with this thread's message and settings, not the admin's integrations.
  const missingBranch = repoAccess && text.startsWith('No repository has the branch');
  const retryable = thread.status === 'failed' && canManage(thread, viewer);
  return (
    <MsgShell lead={<Gutter />}>
      <div
        role="alert"
        className="flex flex-col gap-2 rounded-md border border-bad/40 bg-surface px-3 py-2 text-sm"
      >
        <div className="flex items-start gap-2 text-fg">
          <Icon icon={AlertTriangle} size={14} className="mt-0.5 text-bad-ink" />
          <span>{text}</span>
        </div>
        {missingBranch ? (
          <p className="text-fg-2">
            <Link to="/threads" search={{ from: thread.key }} className="underline">
              Start a new thread with this message
            </Link>
            .
          </p>
        ) : repoAccess ? (
          <p className="text-fg-2">
            Ask an admin to grant access in{' '}
            <Link to="/admin/$section" params={{ section: 'integrations' }} className="underline">
              Admin, Integrations
            </Link>
            , then retry.
          </p>
        ) : null}
        {retryable ? (
          <div>
            <Button
              size="sm"
              disabled={actions.pending || actions.writeState.disabled}
              onClick={actions.retry}
            >
              Retry
            </Button>
          </div>
        ) : null}
      </div>
    </MsgShell>
  );
}

/** An interrupted or failed turn: a muted line. */
export function TurnLine({
  status,
  error,
}: {
  status: 'interrupted' | 'failed';
  error?: string | undefined;
}) {
  return (
    <p className="text-center text-sm text-fg-3">
      {status === 'interrupted' ? 'Interrupted' : `The turn failed${error ? `: ${error}` : ''}`}
    </p>
  );
}
