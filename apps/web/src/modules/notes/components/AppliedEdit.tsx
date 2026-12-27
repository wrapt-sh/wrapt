import { ApiError } from '@wrapt/api-client/query';
import { Button } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useState } from 'react';
import { EntityLink, guardedMutationFn, useWriteState } from '@/shell/sdk';
import { revertEdit } from '../requests';
import { refreshNote } from '../dependents';
import { errorDetail } from '../errors';
import { newDecisionKey, revertProposal } from '../proposals';
import type { AgentEditRecord, EditRevertResult, RevertConflict } from '../types';
import { Attribution, blocks } from './attribution';
import { RelativeWhen } from './format';
import { ChangeView, CHANGED_MESSAGE, useProposalDetail } from './ProposedEdit';

/** The blocks a `409 revert_conflict` names: ADR-0090 puts the current values in `current`. */
function conflictsOf(error: ApiError): RevertConflict[] {
  const current = error.problem?.current as { conflicts?: unknown } | undefined;
  const list = current?.conflicts;
  return Array.isArray(list) ? (list as RevertConflict[]) : [];
}

const PROPOSAL_KEY = /\bPC-\d+\b/;
export const REVERT_CONFLICT_MESSAGE =
  'This edit cannot be reverted: blocks it changed were edited since.';

function counts(edit: AgentEditRecord): string {
  const { changed, inserted, deleted } = edit.summary;
  return [
    changed > 0 ? `${String(changed)} changed` : '',
    inserted > 0 ? `${String(inserted)} inserted` : '',
    deleted > 0 ? `${String(deleted)} deleted` : '',
  ]
    .filter((part) => part !== '')
    .join(', ');
}

/** Blocks a revert left alone, each with its current Markdown in a `pre`. */
function Conflicts({ heading, items }: { heading: string; items: readonly RevertConflict[] }) {
  return (
    <div className="flex flex-col gap-1">
      <p className="text-sm text-fg-2">{heading}</p>
      {items.map((c) => (
        <pre
          key={c.block_id}
          className="overflow-x-auto rounded-sm border border-line-2 p-2 text-sm whitespace-pre-wrap"
        >
          {c.markdown}
        </pre>
      ))}
    </div>
  );
}

/** A recorded agent edit: who, what, when, and how to take it back. */
export function AppliedEdit({ noteKey, edit }: { noteKey: string; edit: AgentEditRecord }) {
  // A direct revert of an edit that came through the review gate answers `409` naming `PC-n`.
  const [learned, setLearned] = useState<string | null>(null);
  const proposal = edit.proposal ?? learned;
  const total = edit.summary.changed + edit.summary.inserted + edit.summary.deleted;
  const summary = counts(edit);
  return (
    <article
      aria-label={`Edit by ${edit.source_ref}${proposal ? ` (${proposal})` : ''}`}
      className="flex flex-col gap-2 rounded-md border border-line-2 p-3"
    >
      <Attribution
        actor={edit.on_behalf_of ? { user_id: edit.on_behalf_of } : null}
        sourceRef={edit.source_ref}
        did={`edited ${blocks(total)}`}
      />
      <p className="flex items-center gap-2 text-sm text-fg-2">
        {proposal ? <EntityLink refId={proposal}>{proposal}</EntityLink> : null}
        <RelativeWhen iso={edit.created_at} />
        {summary === '' ? null : <span>{summary}</span>}
      </p>
      {proposal ? (
        <ProposalEdit noteKey={noteKey} edit={edit} proposal={proposal} />
      ) : (
        <DirectEdit noteKey={noteKey} edit={edit} onProposal={setLearned} />
      )}
    </article>
  );
}

function DirectEdit({
  noteKey,
  edit,
  onProposal,
}: {
  noteKey: string;
  edit: AgentEditRecord;
  onProposal: (key: string) => void;
}) {
  const write = useWriteState();
  const [result, setResult] = useState<EditRevertResult | null>(null);
  const [already, setAlready] = useState(false);
  const revert = useMutation<EditRevertResult>({
    mutationFn: guardedMutationFn(() => revertEdit(noteKey, edit.id)),
    onSuccess: (outcome) => {
      setResult(outcome);
      refreshNote(noteKey);
    },
    onError: (error) => {
      const named =
        error instanceof ApiError && error.status === 409
          ? PROPOSAL_KEY.exec(errorDetail(error, ''))?.[0]
          : undefined;
      if (named !== undefined) onProposal(named);
      else if (error instanceof ApiError && error.status === 409) {
        setAlready(true);
        refreshNote(noteKey);
      }
    },
  });
  const reverted = edit.reverted_at !== null || (result !== null && result.reverted > 0);
  const failure =
    revert.error && !already && !(revert.error instanceof ApiError && revert.error.status === 409)
      ? errorDetail(revert.error, 'Could not revert the edit.')
      : null;
  return (
    <>
      {result !== null && result.reverted > 0 ? (
        <p className="text-md">Reverted {blocks(result.reverted)}</p>
      ) : null}
      {already ? <p className="text-md">Already reverted</p> : null}
      {result !== null && result.conflicts.length > 0 ? (
        <Conflicts heading="Changed since the edit; kept as is" items={result.conflicts} />
      ) : null}
      {failure ? (
        <p role="alert" className="text-md text-bad-ink">
          {failure}
        </p>
      ) : null}
      {reverted && result === null ? (
        <p className="text-md text-fg-2">
          Reverted {edit.reverted_at ? <RelativeWhen iso={edit.reverted_at} /> : null}
        </p>
      ) : null}
      {edit.revertable && !reverted && !already ? (
        <div>
          <Button
            size="sm"
            disabled={revert.isPending || write.disabled}
            title={write.label ?? undefined}
            onClick={() => {
              revert.mutate();
            }}
          >
            Revert this edit
          </Button>
        </div>
      ) : null}
    </>
  );
}

function ProposalEdit({
  noteKey,
  edit,
  proposal,
}: {
  noteKey: string;
  edit: AgentEditRecord;
  proposal: string;
}) {
  const write = useWriteState();
  const detail = useProposalDetail(proposal);
  const [shown, setShown] = useState(false);
  const [conflicts, setConflicts] = useState<readonly RevertConflict[]>([]);
  const loaded = detail.data;
  const reverted = edit.reverted_at !== null || loaded?.state === 'reverted';
  const revert = useMutation({
    mutationFn: guardedMutationFn(revertProposal),
    onSuccess: () => {
      setConflicts([]);
      refreshNote(noteKey);
    },
    onError: (error) => {
      if (error instanceof ApiError && error.status === 409 && error.code === 'revert_conflict') {
        setConflicts(conflictsOf(error));
      } else if (error instanceof ApiError && error.status === 412) {
        void detail.refetch();
      }
    },
  });
  const error = revert.error;
  const message =
    error === null
      ? null
      : error instanceof ApiError && error.status === 409 && error.code === 'revert_conflict'
        ? REVERT_CONFLICT_MESSAGE
        : error instanceof ApiError && error.status === 412
          ? CHANGED_MESSAGE
          : errorDetail(error, 'Could not revert the edit.');
  return (
    <>
      {reverted ? (
        <p className="text-md">Reverted</p>
      ) : (
        <div className="flex gap-2">
          <Button
            size="sm"
            disabled={loaded === undefined || revert.isPending || write.disabled}
            title={write.label ?? undefined}
            onClick={() => {
              if (!loaded) return;
              revert.mutate({
                key: proposal,
                version: loaded.version,
                idempotencyKey: newDecisionKey(),
              });
            }}
          >
            Revert
          </Button>
          <Button
            size="sm"
            variant="ghost"
            aria-expanded={shown}
            onClick={() => {
              setShown((value) => !value);
            }}
          >
            {shown ? 'Hide the change' : 'Show the change'}
          </Button>
        </div>
      )}
      {reverted ? (
        <div>
          <Button
            size="sm"
            variant="ghost"
            aria-expanded={shown}
            onClick={() => {
              setShown((value) => !value);
            }}
          >
            {shown ? 'Hide the change' : 'Show the change'}
          </Button>
        </div>
      ) : null}
      {message ? (
        <p role="alert" className="text-md text-bad-ink">
          {message}
        </p>
      ) : null}
      {conflicts.length > 0 ? (
        <Conflicts heading="Blocks edited since; nothing was changed" items={conflicts} />
      ) : null}
      {shown ? <ChangeView detail={detail} /> : null}
    </>
  );
}
