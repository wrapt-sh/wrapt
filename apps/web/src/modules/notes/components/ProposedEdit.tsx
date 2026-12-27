import { ApiError } from '@wrapt/api-client/query';
import { Button, Markdown, ProseDiff } from '@wrapt/ui';
import { useMutation, useQuery, type UseQueryResult } from '@tanstack/react-query';
import { useId, useState, type ReactNode } from 'react';
import { EntityLink, guardedMutationFn, useWriteState } from '@/shell/sdk';
import { DEPENDENT_OPTIONS, refreshNote } from '../dependents';
import { errorDetail } from '../errors';
import {
  approveProposal,
  newDecisionKey,
  proposalQuery,
  rejectProposal,
  REJECT_REASONS,
  type ProposalDetail,
  type ProposalListItem,
  type RejectReasonCode,
} from '../proposals';
import { Attribution } from './attribution';
import { RelativeWhen } from './format';

export const STALE_MESSAGE =
  'This proposal no longer applies: the page changed. Ask the agent to redo it.';
export const CHANGED_MESSAGE =
  'This proposal changed while you were looking. Check it and decide again.';

/** One proposal's detail, with nothing kept after the view goes (D17). */
export function useProposalDetail(key: string): UseQueryResult<ProposalDetail> {
  return useQuery({ ...proposalQuery(key), ...DEPENDENT_OPTIONS });
}

/**
 * The change of a proposal in one of its three distinct states: loading, failed with Retry, and
 * not visible to this reader (redacted or without a diff). A loaded `long_text` diff is the
 * Markdown source with `ProseDiff`.
 */
export function ChangeView({ detail }: { detail: UseQueryResult<ProposalDetail> }) {
  if (detail.data === undefined) {
    if (detail.isError) {
      return (
        <div className="flex items-center gap-2 text-md text-fg-2">
          <span role="alert">Could not load the change</span>
          <Button
            variant="ghost"
            size="sm"
            onClick={() => {
              void detail.refetch();
            }}
          >
            Retry
          </Button>
        </div>
      );
    }
    return (
      <p role="status" className="text-md text-fg-2">
        Loading the change…
      </p>
    );
  }
  const diff = detail.data.diff;
  if (detail.data.redacted || !diff)
    return <p className="text-md text-fg-2">You cannot see this change</p>;
  if (diff.class !== 'long_text')
    return <p className="text-md text-fg-2">This kind of change is not shown here</p>;
  return (
    <ProseDiff
      label="Change"
      before={diff.before_md}
      after={diff.after_md}
      className="rounded-md border border-line-2 p-2"
    />
  );
}

function decisionError(error: unknown): string {
  if (error instanceof ApiError) {
    if (error.status === 409 && error.code === 'proposal_stale') return STALE_MESSAGE;
    if (error.status === 412) return CHANGED_MESSAGE;
  }
  return errorDetail(error, 'Could not save the decision.');
}

/** A pending `notes.edit` proposal: who proposed it and why, the diff, Approve and Reject. */
export function ProposedEdit({ item, noteKey }: { item: ProposalListItem; noteKey: string }) {
  const write = useWriteState();
  const detail = useProposalDetail(item.key);
  const loaded = detail.data;
  const decidable = loaded !== undefined && !loaded.redacted && loaded.diff != null;
  const [rejecting, setRejecting] = useState(false);
  const [reason, setReason] = useState<RejectReasonCode>('wrong');
  const [note, setNote] = useState('');
  const reasonId = useId();
  const noteId = useId();

  const done = (): void => {
    refreshNote(noteKey);
  };
  const failed = (error: unknown): void => {
    // `412`: the proposal moved on; the next decision must carry its new version.
    if (error instanceof ApiError && error.status === 412) void detail.refetch();
  };
  const approve = useMutation({
    mutationFn: guardedMutationFn(approveProposal),
    onSuccess: done,
    onError: failed,
  });
  const reject = useMutation({
    mutationFn: guardedMutationFn(rejectProposal),
    onSuccess: done,
    onError: failed,
  });
  const pending = approve.isPending || reject.isPending;
  const error = approve.error ?? reject.error;
  const blocked = !decidable || pending || write.disabled;

  const onApprove = (): void => {
    if (!loaded) return;
    reject.reset();
    approve.mutate({
      key: item.key,
      version: loaded.version,
      targetVersion: loaded.base_version ?? null,
      idempotencyKey: newDecisionKey(),
    });
  };
  const onReject = (): void => {
    if (!loaded) return;
    approve.reset();
    reject.mutate({
      key: item.key,
      version: loaded.version,
      reason,
      note: note.trim(),
      idempotencyKey: newDecisionKey(),
    });
  };

  return (
    <article
      aria-label={`Proposal ${item.key}`}
      className="flex flex-col gap-2 rounded-md border border-line-2 p-3"
    >
      <Attribution actor={item.proposer} sourceRef={item.source_ref} did="proposed an edit" />
      <p className="flex items-center gap-2 text-sm text-fg-2">
        <EntityLink refId={item.key}>{item.key}</EntityLink>
        <RelativeWhen iso={item.created_at} />
      </p>
      {loaded?.rationale_md ? (
        <div className="text-md">
          <Markdown
            markdown={loaded.rationale_md}
            renderRef={(ref, label): ReactNode => (
              <EntityLink refId={ref}>{label ?? ref}</EntityLink>
            )}
          />
        </div>
      ) : null}
      <ChangeView detail={detail} />
      {error ? (
        <p role="alert" className="text-md text-bad-ink">
          {decisionError(error)}
        </p>
      ) : null}
      {rejecting ? (
        <div className="flex flex-col gap-2">
          <label htmlFor={reasonId} className="text-sm text-fg-2">
            Reason
          </label>
          <select
            id={reasonId}
            value={reason}
            onChange={(e) => {
              setReason(e.target.value as RejectReasonCode);
            }}
            className="h-8 rounded-md border border-line-2 bg-surface px-2 text-md"
          >
            {REJECT_REASONS.map((r) => (
              <option key={r.value} value={r.value}>
                {r.label}
              </option>
            ))}
          </select>
          <label htmlFor={noteId} className="text-sm text-fg-2">
            Note (optional)
          </label>
          <textarea
            id={noteId}
            value={note}
            maxLength={2000}
            onChange={(e) => {
              setNote(e.target.value);
            }}
            className="min-h-16 rounded-md border border-line-2 bg-surface p-2 text-md"
          />
          <div className="flex gap-2">
            <Button size="sm" disabled={blocked} onClick={onReject}>
              Reject proposal
            </Button>
            <Button
              size="sm"
              variant="ghost"
              onClick={() => {
                setRejecting(false);
              }}
            >
              Cancel
            </Button>
          </div>
        </div>
      ) : (
        <div className="flex gap-2">
          <Button
            size="sm"
            variant="primary"
            disabled={blocked}
            title={write.label ?? undefined}
            onClick={onApprove}
          >
            Approve
          </Button>
          <Button
            size="sm"
            disabled={blocked}
            title={write.label ?? undefined}
            onClick={() => {
              setRejecting(true);
            }}
          >
            Reject
          </Button>
        </div>
      )}
    </article>
  );
}
