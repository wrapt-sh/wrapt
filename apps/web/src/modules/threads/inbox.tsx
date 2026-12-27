import { buttonVariants } from '@wrapt/ui';
import { parseQueryKey } from '@wrapt/api-client/query';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { EntityChip } from '@/shell/sdk';
import { threadQuery } from './api';
import { useThreadActions } from './hooks/use-thread-actions';

/*
 * The Inbox renderers of Threads (AG6b F3, D14). The shell hands a renderer only the item id, so
 * the item is read from the shell's inbox lists in the query cache (the Inbox and Home both keep
 * them mounted while an item shows). The shell's own primary button handles `reply` and `review`
 * items; the renderer's action shows for `custom` items, whose detail it owns, and is the only way
 * to retry a failed thread.
 */

interface Item {
  id: string;
  subject_ref?: string | null;
  primary_action?: string;
}

const isItem = (value: unknown): value is Item =>
  typeof value === 'object' && value !== null && 'id' in value;

function useInboxItem(id: string): Item | undefined {
  const queryClient = useQueryClient();
  const found = queryClient
    .getQueryCache()
    .findAll({
      predicate: (query) => {
        const key = parseQueryKey(query.queryKey);
        return key?.module === 'shell' && key.kind === 'list' && key.collection === 'inbox';
      },
    })
    .flatMap((query) => {
      const data = query.state.data as
        { items?: unknown[]; pages?: { items?: unknown[] }[] } | undefined;
      return [...(data?.items ?? []), ...(data?.pages ?? []).flatMap((page) => page.items ?? [])];
    })
    .find((item) => isItem(item) && item.id === id);
  return found as Item | undefined;
}

const ACTION = buttonVariants({ size: 'sm' });
const stop = (event: { stopPropagation: () => void }): void => {
  event.stopPropagation();
};

function ThreadLink({ threadKey, label }: { threadKey: string; label: string }) {
  return (
    <Link to="/threads/$key" params={{ key: threadKey }} className={ACTION} onClick={stop}>
      {label}
    </Link>
  );
}

function RetryButton({ threadKey }: { threadKey: string }) {
  const thread = useQuery(threadQuery(threadKey));
  const actions = useThreadActions({ key: threadKey, version: thread.data?.version ?? 0 });
  return (
    <button
      type="button"
      className={ACTION}
      disabled={!thread.data || actions.writeState.disabled || actions.pending}
      onClick={(event) => {
        event.stopPropagation();
        actions.retry();
      }}
    >
      Retry
    </button>
  );
}

type Action = 'reply' | 'review' | 'retry' | 'accept' | 'open' | 'pool';

function Renderer({ id, action }: { id: string; action: Action }) {
  const item = useInboxItem(id);
  const ref = item?.subject_ref ?? null;
  const showAction = item?.primary_action === 'custom';
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-2 text-sm text-fg-2">
      {ref ? <EntityChip refId={ref} /> : null}
      {showAction && action === 'pool' ? (
        <Link
          to="/admin/$section"
          params={{ section: 'threads.pool' }}
          className={ACTION}
          onClick={stop}
        >
          Open pool
        </Link>
      ) : null}
      {showAction && ref && action === 'retry' ? <RetryButton threadKey={ref} /> : null}
      {showAction && ref && action === 'reply' ? (
        <ThreadLink threadKey={ref} label="Reply" />
      ) : null}
      {showAction && ref && action === 'review' ? (
        <ThreadLink threadKey={ref} label="Review" />
      ) : null}
      {showAction && ref && action === 'accept' ? (
        <ThreadLink threadKey={ref} label="Accept" />
      ) : null}
      {showAction && ref && action === 'open' ? <ThreadLink threadKey={ref} label="Open" /> : null}
    </div>
  );
}

export const WaitingForReply = ({ id }: { id: string }) => <Renderer id={id} action="reply" />;
export const ApprovalRequested = ({ id }: { id: string }) => <Renderer id={id} action="review" />;
export const Failed = ({ id }: { id: string }) => <Renderer id={id} action="retry" />;
export const HandoverRequested = ({ id }: { id: string }) => <Renderer id={id} action="accept" />;
export const TtlWarning = ({ id }: { id: string }) => <Renderer id={id} action="open" />;
export const BucketUnhealthy = ({ id }: { id: string }) => <Renderer id={id} action="pool" />;
export const Containment = ({ id }: { id: string }) => <Renderer id={id} action="review" />;
