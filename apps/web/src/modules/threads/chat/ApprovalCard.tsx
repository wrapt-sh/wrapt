import { newIdempotencyKey } from '@wrapt/api-client/query';
import { Button, Icon, Textarea } from '@wrapt/ui';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { ClipboardList, ShieldQuestion } from 'lucide-react';
import { useState } from 'react';
import { guardedMutationFn, PersonName, useWriteState } from '@/shell/sdk';
import { approvalsQuery } from '../api';
import { reportFailure } from '../hooks/use-thread-actions';
import { resolveApproval } from '../requests';
import type { ApprovalDecision } from '../types';
import { RichText } from './MessageRows';
import { Gutter, MsgShell } from './parts';
import type { ApprovalRow } from './timeline';

const DECISION_TEXT: Record<ApprovalDecision, string> = {
  allow_once: 'Allowed once',
  allow_thread: 'Allowed for this thread',
  deny: 'Denied',
};

/** The driver's message on an approval nobody decided: a stop, an interrupt or *Send now*. */
const CANCELLED = 'Approval cancelled';

/** The plan the agent proposes (`details.plan_md`), as Markdown. */
function PlanBody({ row }: { row: ApprovalRow }) {
  const d = row.details;
  const md =
    typeof d === 'object' &&
    d !== null &&
    typeof (d as Record<string, unknown>)['plan_md'] === 'string'
      ? String((d as Record<string, unknown>)['plan_md'])
      : '';
  if (md.trim() === '') return null;
  return (
    <div className="max-h-96 overflow-y-auto rounded-sm border border-line bg-bg px-3 py-2">
      <RichText text={md} />
    </div>
  );
}

/**
 * The plan approval (TC5, mockup `askCard` with `kind: 'plan'`): the plan, *Start on this plan*
 * (`allow_once`) and *Keep planning* (`deny` with an optional note), and "or reply below": a
 * message posted meanwhile is the note too. A viewer sees it read-only.
 */
function PlanCard({
  row,
  canAnswer,
  busy,
  answered,
  onAnswer,
}: {
  row: ApprovalRow;
  canAnswer: boolean;
  busy: boolean;
  answered: boolean;
  onAnswer: (vars: { decision: ApprovalDecision; message?: string }) => void;
}) {
  const [noting, setNoting] = useState(false);
  const [note, setNote] = useState('');
  return (
    <MsgShell lead={<Gutter />}>
      <div
        role="group"
        aria-label="Plan"
        data-ask="plan"
        className="flex flex-col gap-1.5 rounded-[9px] border border-[color-mix(in_oklab,var(--warn)_55%,var(--line))] bg-[color-mix(in_oklab,var(--warn)_8%,var(--surface))] px-3 py-2.5 text-[12.5px]"
      >
        <div className="flex items-start gap-[7px] leading-normal font-medium text-fg">
          <Icon icon={ClipboardList} size={14} className="mt-0.5 flex-none text-warn-ink" />
          Start on this plan?
        </div>
        {/* Under the question, as the mockup's `.th-ask-a`: indented past the icon. */}
        <div data-ask-body className="flex flex-col gap-1.5 pl-[21px]">
          <PlanBody row={row} />
          {row.status === 'resolved' && row.decision === 'deny' && row.message === CANCELLED ? (
            <p className="text-fg-3">Cancelled</p>
          ) : row.status === 'resolved' && row.decision ? (
            <p className="text-fg-2">
              {row.decision === 'deny' ? 'Kept planning' : 'Started on this plan'}
              {row.decision !== 'deny' && row.decidedBy ? (
                <>
                  {' by '}
                  <PersonName userId={row.decidedBy} />
                </>
              ) : null}
              {row.message ? `: ${row.message}` : ''}
            </p>
          ) : row.status === 'expired' ? (
            <p className="text-fg-3">This request expired.</p>
          ) : !canAnswer ? (
            <p className="text-fg-3">Waiting for the owner or a collaborator to answer.</p>
          ) : answered ? (
            <p className="text-fg-3">Answered.</p>
          ) : noting ? (
            <div className="flex flex-col gap-2">
              <Textarea
                aria-label="Note for the agent"
                placeholder="What should change in the plan? (optional)"
                rows={2}
                value={note}
                onChange={(event) => {
                  setNote(event.target.value);
                }}
              />
              <div className="flex gap-2">
                <Button
                  size="sm"
                  variant="primary"
                  disabled={busy}
                  onClick={() => {
                    onAnswer({
                      decision: 'deny',
                      ...(note.trim() ? { message: note.trim() } : {}),
                    });
                  }}
                >
                  Keep planning
                </Button>
                <Button
                  size="sm"
                  variant="ghost"
                  onClick={() => {
                    setNoting(false);
                  }}
                >
                  Cancel
                </Button>
              </div>
            </div>
          ) : (
            <div className="flex flex-wrap items-center gap-1.5">
              <Button
                size="sm"
                variant="primary"
                disabled={busy}
                onClick={() => {
                  onAnswer({ decision: 'allow_once' });
                }}
              >
                Start on this plan
              </Button>
              <Button
                size="sm"
                disabled={busy}
                onClick={() => {
                  setNoting(true);
                }}
              >
                Keep planning
              </Button>
              <span className="ml-1 text-xs text-fg-3">or reply below</span>
            </div>
          )}
        </div>
      </div>
    </MsgShell>
  );
}

/** What is asked, in words: the tool and command for a tool request; the question otherwise. */
function Details({ row }: { row: ApprovalRow }) {
  const d = row.details;
  if (typeof d === 'string') return <p>{d}</p>;
  if (typeof d !== 'object' || d === null) return null;
  const rec = d as Record<string, unknown>;
  const command = typeof rec['command'] === 'string' ? rec['command'] : undefined;
  const reason = typeof rec['reason'] === 'string' ? rec['reason'] : undefined;
  const question = typeof rec['question'] === 'string' ? rec['question'] : undefined;
  return (
    <>
      {question ? <p>{question}</p> : null}
      {command ? (
        <pre className="overflow-x-auto rounded-sm border border-line bg-bg px-2 py-1 font-mono text-xs whitespace-pre-wrap">
          {command}
        </pre>
      ) : null}
      {reason ? <p className="text-fg-3">{reason}</p> : null}
    </>
  );
}

/**
 * An approval request (THR-FR-20). The owner and collaborators answer with Allow once, Allow for
 * this thread or Deny… (with an optional message); a viewer sees it read-only. A resolved card
 * says what was decided and by whom.
 */
export function ApprovalCard({
  row,
  threadKey,
  canAnswer,
}: {
  row: ApprovalRow;
  threadKey: string;
  canAnswer: boolean;
}) {
  const queryClient = useQueryClient();
  const writeState = useWriteState();
  const [denying, setDenying] = useState(false);
  const [message, setMessage] = useState('');
  const resolve = useMutation({
    mutationFn: guardedMutationFn((vars: { decision: ApprovalDecision; message?: string }) =>
      resolveApproval(
        threadKey,
        row.approvalId,
        { decision: vars.decision, ...(vars.message ? { message: vars.message } : {}) },
        newIdempotencyKey(),
      ),
    ),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: approvalsQuery(threadKey).queryKey });
    },
    onError: (error) => {
      reportFailure('Could not answer the request', error);
    },
  });
  const answered = resolve.isSuccess || row.status !== 'pending';
  const busy = resolve.isPending || writeState.disabled;
  if (row.approvalKind === 'plan')
    return (
      <PlanCard
        row={row}
        canAnswer={canAnswer}
        busy={busy}
        answered={answered}
        onAnswer={(vars) => {
          resolve.mutate(vars);
        }}
      />
    );
  const what = row.tool
    ? `Allow ${row.tool}?`
    : row.approvalKind === 'question'
      ? 'A question'
      : 'Approval needed';

  return (
    <MsgShell lead={<Gutter />}>
      <div
        role="group"
        aria-label={what}
        className="flex flex-col gap-2 rounded-md border border-line-2 bg-surface px-3 py-2 text-sm"
      >
        <div className="flex items-center gap-2 font-medium text-fg">
          <Icon icon={ShieldQuestion} size={14} />
          {what}
        </div>
        <Details row={row} />
        {row.status === 'resolved' && row.decision ? (
          <p className="text-fg-2">
            {DECISION_TEXT[row.decision]}
            {row.decidedBy ? (
              <>
                {' by '}
                <PersonName userId={row.decidedBy} />
              </>
            ) : null}
            {row.message ? `: ${row.message}` : ''}
          </p>
        ) : row.status === 'expired' ? (
          <p className="text-fg-3">This request expired.</p>
        ) : !canAnswer ? (
          <p className="text-fg-3">Waiting for the owner or a collaborator to answer.</p>
        ) : answered ? (
          <p className="text-fg-3">Answered.</p>
        ) : denying ? (
          <div className="flex flex-col gap-2">
            <Textarea
              aria-label="Message for the agent"
              placeholder="Tell the agent why (optional)"
              rows={2}
              value={message}
              onChange={(event) => {
                setMessage(event.target.value);
              }}
            />
            <div className="flex gap-2">
              <Button
                size="sm"
                variant="primary"
                disabled={busy}
                onClick={() => {
                  resolve.mutate({
                    decision: 'deny',
                    ...(message.trim() ? { message: message.trim() } : {}),
                  });
                }}
              >
                Deny
              </Button>
              <Button
                size="sm"
                variant="ghost"
                onClick={() => {
                  setDenying(false);
                }}
              >
                Cancel
              </Button>
            </div>
          </div>
        ) : (
          <div className="flex flex-wrap gap-2">
            <Button
              size="sm"
              variant="primary"
              disabled={busy}
              onClick={() => {
                resolve.mutate({ decision: 'allow_once' });
              }}
            >
              Allow once
            </Button>
            <Button
              size="sm"
              disabled={busy}
              onClick={() => {
                resolve.mutate({ decision: 'allow_thread' });
              }}
            >
              Allow for this thread
            </Button>
            <Button
              size="sm"
              disabled={busy}
              onClick={() => {
                setDenying(true);
              }}
            >
              Deny…
            </Button>
          </div>
        )}
      </div>
    </MsgShell>
  );
}
