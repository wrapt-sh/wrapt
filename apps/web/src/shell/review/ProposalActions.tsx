import { Button, DialogBody, DialogFooter } from '@wrapt/ui';
import { useState } from 'react';
import { useShortcuts, useShortcutScope } from '@/shell/keyboard/hooks';
import { useShellServices } from '@/shell/services';
import { WriteGate, WriteNote } from '@/shell/states/WriteGate';
import { getWriteState } from '@/data/write-guard';
import type { ApproveBody, Proposal, ProposalAction, RejectBody } from './api';
import { canDecide, canRetry, canRevert, identifies, isOutreach } from './model';
import { DecisionDialog, DecisionValidation } from './DecisionDialog';
import { EditApproveDialog, editableFields, readableFields } from './EditApproveDialog';
import { peekReviewEdit } from '../mail/draftStore';
import { OutreachButtons, OutreachNotEnabled } from './OutreachActions';
import { onBehalfOf } from './OutreachCard';
import { RejectDialog } from './RejectDialog';
import { OutboundPreview } from './DiffView';
import { CurrentValues, ReviewAgain, snapshotFields } from './ReviewAgain';
import { useDecision, useReviewGeneration, type DecisionRequest } from './useDecision';

interface OpenDialog {
  kind: 'edit' | 'reject' | 'outbound' | 'revert';
  key: string;
  versionOpened: number;
  generation: number;
  proposal: Proposal;
  fields: string[];
  recoveryVersion?: number;
}

export function ProposalActions({
  proposalKey,
  proposal: p,
  queryError = false,
}: {
  proposalKey: string;
  proposal: Proposal | undefined;
  queryError?: boolean;
}) {
  const { user } = useShellServices();
  const decision = useDecision(proposalKey);
  const [dialog, setDialog] = useState<OpenDialog>();
  const [revertSnapshot, setRevertSnapshot] = useState<{
    request: DecisionRequest;
    version: number;
  }>();
  const [notice, setNotice] = useState<string>();
  const generation = useReviewGeneration(!!dialog || !!decision.failure);
  const fields = p ? readableFields(p) : [];
  const inaccessible = !p || queryError || p.redacted || !identifies(p, proposalKey);
  const issue = decision.failure;
  const revertConflict = issue?.problem.kind === 'revert_conflict' ? issue : undefined;
  const createdRevertConflict = !!revertConflict && p?.class === 'entity_create';
  // A refused revert advances the proposal without an ETag. Bind to the first displayed
  // settled attempt; later versions must discard the snapshot rather than bind it again.
  if (
    revertConflict &&
    p &&
    revertSnapshot?.request !== revertConflict.request &&
    p.version !== revertConflict.request.version &&
    p.op == null &&
    p.error?.code === 'revert_conflict'
  )
    setRevertSnapshot({ request: revertConflict.request, version: p.version });
  if (!revertConflict && revertSnapshot) setRevertSnapshot(undefined);
  const stale =
    issue?.problem.kind === 'stale' &&
    (issue.request.action === 'approve' || issue.request.action === 'retry')
      ? issue
      : undefined;
  const invalidIssue =
    !!issue &&
    (inaccessible ||
      (!createdRevertConflict && snapshotFields(issue).some((field) => !fields.includes(field))) ||
      (revertConflict &&
        ((p.state !== 'applied' && p.state !== 'auto_applied') ||
          (revertSnapshot?.request === revertConflict.request &&
            p.version !== revertSnapshot.version))) ||
      (stale &&
        ((stale.request.action === 'approve'
          ? p.state !== 'pending' || p.decision != null
          : p.state !== 'failed') ||
          p.op != null ||
          (p.version !== stale.request.version &&
            p.version !==
              (stale.problem.kind === 'stale' ? stale.problem.recoveryVersion : undefined)))));
  if (invalidIssue) decision.clearFailure();
  const recovery = invalidIssue ? undefined : stale;
  const dialogInvalid =
    !!dialog &&
    (inaccessible ||
      dialog.key !== proposalKey ||
      dialog.generation !== generation ||
      (dialog.kind === 'edit' &&
        (p.state !== 'pending' ||
          p.decision != null ||
          p.op != null ||
          dialog.fields.some((field) => !fields.includes(field)))) ||
      (dialog.kind !== 'edit' && p.state !== dialog.proposal.state));
  if (dialogInvalid) {
    setDialog(undefined);
    setNotice(
      dialog.kind === 'edit'
        ? 'Draft discarded because this proposal or your access changed.'
        : 'The decision dialog closed because this proposal or your access changed.',
    );
  }
  const open = dialogInvalid ? undefined : dialog;
  if (open?.kind === 'revert' && issue?.problem.kind === 'revert_conflict') setDialog(undefined);
  if (
    open &&
    recovery?.problem.kind === 'stale' &&
    recovery.problem.recoveryVersion !== undefined &&
    open.recoveryVersion !== recovery.problem.recoveryVersion
  ) {
    setDialog({ ...open, recoveryVersion: recovery.problem.recoveryVersion });
  }
  const eligible = !inaccessible;
  const decideOffered = eligible && canDecide(p, user);
  const outreach = !__WRAPT_CORE__ && eligible && isOutreach(p);
  // An email draft is edited only by the person it is on behalf of (ADR-0110 section 11 M3).
  const mayEditEmail = outreach && user.id === onBehalfOf(p);
  const editOffered =
    decideOffered &&
    (p.class === 'entity_patch' || p.class === 'long_text' || (outreach && mayEditEmail));
  const mailOff = !__WRAPT_CORE__ && !invalidIssue && issue?.problem.kind === 'mail_not_enabled';
  const retryOffered = eligible && canRetry(p, user);
  const revertOffered = eligible && canRevert(p, user);

  function close() {
    setDialog(undefined);
    decision.clearFailure();
  }
  function show(kind: OpenDialog['kind'], version?: number) {
    if (!p || decision.pending || getWriteState().disabled) return;
    decision.clearFailure();
    setNotice(undefined);
    setDialog({
      kind,
      key: proposalKey,
      versionOpened: version ?? p.version,
      generation,
      proposal: structuredClone(p),
      fields: kind === 'edit' ? editableFields(p) : [],
    });
  }
  // Back from Google with an edit kept in the dialog: reopen the editor with it (once). Like the
  // dialog checks above, this adjusts state during render.
  const [restoreChecked, setRestoreChecked] = useState(false);
  if (!restoreChecked && decideOffered && outreach) {
    setRestoreChecked(true);
    const kept = peekReviewEdit(proposalKey);
    if (kept?.version === p.version && mayEditEmail && !getWriteState().disabled)
      setDialog({
        kind: 'edit',
        key: proposalKey,
        versionOpened: p.version,
        generation,
        proposal: structuredClone(p),
        fields: editableFields(p),
      });
  }
  async function submit(action: ProposalAction, body: ApproveBody | RejectBody, version: number) {
    if (await decision.run(action, body, version)) setDialog(undefined);
  }
  function approve() {
    if (!decideOffered) return;
    if (p.class === 'outbound_action' && !isOutreach(p)) show('outbound');
    else void submit('approve', {}, p.version);
  }
  const shortcutsEnabled = !decision.pending && !open && !recovery && !getWriteState().disabled;
  useShortcutScope('route:review', eligible);
  useShortcuts([
    {
      id: 'shell.review.approve',
      keys: 'a',
      scope: 'route:review',
      group: 'Review',
      label: 'Approve proposal',
      when: () => shortcutsEnabled && decideOffered,
      run: approve,
    },
    {
      id: 'shell.review.edit',
      keys: 'e',
      scope: 'route:review',
      group: 'Review',
      label: 'Edit & approve',
      when: () => shortcutsEnabled && editOffered,
      run: () => {
        show('edit');
      },
    },
    {
      id: 'shell.review.reject',
      keys: 'r',
      scope: 'route:review',
      group: 'Review',
      label: 'Reject proposal',
      when: () => shortcutsEnabled && decideOffered,
      run: () => {
        show('reject');
      },
    },
  ]);
  const error =
    !invalidIssue && issue?.problem.kind === 'validation'
      ? (issue.problem.detail ?? 'This decision is invalid')
      : undefined;
  // The edit dialog stays open on a refused send, so it says why there; the card shows the prompt.
  const dialogError =
    error ??
    (mailOff
      ? 'Email is not enabled on your Google connection. Reconnect Google, then send again.'
      : undefined);
  const reviewAgain =
    recovery && p ? (
      <ReviewAgain
        issue={recovery}
        proposal={p}
        pending={decision.pending}
        onReject={() => {
          show(
            'reject',
            recovery.problem.kind === 'stale' ? recovery.problem.recoveryVersion : undefined,
          );
        }}
        onRebase={() => {
          const problem = recovery.problem;
          if (problem.kind !== 'stale' || !problem.currentVersion || !problem.recoveryVersion)
            return;
          void submit(
            recovery.request.action,
            { ...recovery.request.body, target_version: problem.currentVersion },
            problem.recoveryVersion,
          );
        }}
      />
    ) : null;

  return (
    <>
      {notice && (
        <p role="status" className="text-sm text-fg-2">
          {notice}
        </p>
      )}
      {!inaccessible && (
        <>
          {!recovery && (decideOffered || retryOffered || revertOffered) && (
            <>
              {outreach && decideOffered && <OutreachNotEnabled forced={mailOff} />}
              <div
                role="group"
                aria-label="Proposal actions"
                className="flex flex-wrap gap-2 border-t border-line pt-4"
              >
                {decideOffered && outreach && (
                  <OutreachButtons
                    pending={decision.pending}
                    forcedOff={mailOff}
                    canEdit={mayEditEmail}
                    onSend={approve}
                    onEdit={() => {
                      show('edit');
                    }}
                    onReject={() => {
                      show('reject');
                    }}
                  />
                )}
                {decideOffered && !outreach && (
                  <>
                    <WriteGate>
                      {(blocked) => (
                        <Button
                          variant="primary"
                          disabled={blocked || decision.pending}
                          onClick={approve}
                        >
                          Approve
                        </Button>
                      )}
                    </WriteGate>
                    {editOffered && (
                      <WriteGate>
                        {(blocked) => (
                          <Button
                            disabled={blocked || decision.pending}
                            onClick={() => {
                              show('edit');
                            }}
                          >
                            Edit & approve
                          </Button>
                        )}
                      </WriteGate>
                    )}
                    <WriteGate>
                      {(blocked) => (
                        <Button
                          disabled={blocked || decision.pending}
                          onClick={() => {
                            show('reject');
                          }}
                        >
                          Reject
                        </Button>
                      )}
                    </WriteGate>
                  </>
                )}
                {retryOffered && (
                  <WriteGate>
                    {(blocked) => (
                      <Button
                        variant="primary"
                        disabled={blocked || decision.pending}
                        onClick={() => {
                          void submit('retry', {}, p.version);
                        }}
                      >
                        Retry
                      </Button>
                    )}
                  </WriteGate>
                )}
                {revertOffered && (
                  <WriteGate>
                    {(blocked) => (
                      <Button
                        disabled={blocked || decision.pending}
                        onClick={() => {
                          show('revert');
                        }}
                      >
                        Revert
                      </Button>
                    )}
                  </WriteGate>
                )}
              </div>
              <WriteNote />
            </>
          )}
          {open?.kind !== 'edit' && reviewAgain}
          {!invalidIssue && issue?.problem.kind === 'revert_conflict' && (
            <section
              aria-label="Current target values"
              className="space-y-3 rounded-md border border-line-2 bg-sunken p-3"
            >
              <h3 className="font-medium">
                Can't revert: the target changed after this was applied
              </h3>
              <CurrentValues current={issue.problem.currentFields ?? issue.problem.current} />
            </section>
          )}
          {!open && <DecisionValidation message={error} />}
        </>
      )}
      {open?.kind === 'edit' && p && (
        <EditApproveDialog
          opened={open.proposal}
          displayedVersion={p.version}
          expectedVersion={open.recoveryVersion}
          pending={decision.pending}
          error={dialogError}
          mailOff={mailOff}
          recovery={reviewAgain}
          onClose={close}
          onSubmit={(body) => {
            void submit('approve', body, open.versionOpened);
          }}
        />
      )}
      {open?.kind === 'reject' && (
        <RejectDialog
          pending={decision.pending}
          error={error}
          onClose={close}
          onSubmit={(body) => {
            void submit('reject', body, open.versionOpened);
          }}
        />
      )}
      {(open?.kind === 'outbound' || open?.kind === 'revert') && (
        <DecisionDialog
          title={open.kind === 'outbound' ? 'Approve outbound action?' : 'Revert this change?'}
          description={
            open.kind === 'outbound'
              ? 'Confirm the full text and recipients before sending.'
              : 'Restore the values from before this proposal was applied.'
          }
          onClose={close}
        >
          <DialogBody>
            {open.kind === 'outbound' && open.proposal.diff?.class === 'outbound_action' && (
              <OutboundPreview diff={open.proposal.diff} />
            )}
            <DecisionValidation message={error} />
            <WriteNote />
          </DialogBody>
          <DialogFooter>
            <Button onClick={close}>Cancel</Button>
            <WriteGate>
              {(blocked) => (
                <Button
                  variant="primary"
                  disabled={blocked || decision.pending}
                  onClick={() => {
                    void submit(
                      open.kind === 'outbound' ? 'approve' : 'revert',
                      {},
                      open.versionOpened,
                    );
                  }}
                >
                  {open.kind === 'outbound' ? 'Approve' : 'Revert'}
                </Button>
              )}
            </WriteGate>
          </DialogFooter>
        </DecisionDialog>
      )}
    </>
  );
}
