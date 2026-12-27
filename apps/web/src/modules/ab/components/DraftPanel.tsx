import { Button, Icon, cn } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { Check } from 'lucide-react';
import { useState } from 'react';
import { useCurrentUser } from '@/shell/sdk';
import type { Checklist, Experiment } from '../types';
import { approveExperiment, startExperiment, submitExperiment } from '../writes';
import { RejectDialog } from './DecisionDialogs';
import { DraftEditor, editorFor, type EditorKey } from './DraftEditors';
import { ErrorLine, errorText } from './form';

/** Settings the checklist does not list as items but a draft still has (audience, price). */
const MORE: readonly (readonly [EditorKey, string])[] = [
  ['audience', 'Audience and coverage'],
  ['price', 'Price change'],
];

function Mark({ state }: { state: string }) {
  if (state === 'done')
    return (
      <span className="text-good-ink" role="img" aria-label="Done">
        <Icon icon={Check} size={13} />
      </span>
    );
  return (
    <span
      role="img"
      aria-label={state === 'warning' ? 'Warning' : 'Missing'}
      className={cn(
        'inline-block size-3.5 shrink-0 rounded-full border-[1.5px] border-dashed',
        state === 'warning' ? 'border-warn' : 'border-line-2',
      )}
    />
  );
}

/**
 * Submit, approve, reject and launch (ABT-FR-04, ABT-FR-06): the controls of a draft or a test in
 * review. *Submit for review* waits for a complete checklist; *Approve* and *Reject…* are for a
 * reviewer (shown to every signed-in non-guest: the server holds `ab.reviewers` and says so when
 * it refuses); *Launch test* needs an approval and a complete checklist.
 */
function ReviewBar({ e, checklist }: { e: Experiment; checklist: Checklist | undefined }) {
  const user = useCurrentUser();
  // The reviewer list (`ab.reviewers`) is a setting a member cannot read: show the controls to
  // everyone who can write and let the server decide.
  const reviewer = user.role !== 'guest';
  const ready = checklist?.ready === true;
  const [problem, setProblem] = useState<string | undefined>();
  const [rejecting, setRejecting] = useState(false);
  const step = useMutation({
    mutationFn: (verb: 'submit' | 'approve' | 'start') =>
      verb === 'submit'
        ? submitExperiment(e.key, e.version)
        : verb === 'approve'
          ? approveExperiment(e.key, e.version)
          : startExperiment(e.key, e.version),
    onMutate: () => {
      setProblem(undefined);
    },
    onError: (error) => {
      setProblem(errorText(error));
    },
  });
  const inReview = e.status === 'review';
  const approved = inReview && e.review_state === 'approved';
  const pending = inReview && !approved;
  return (
    <div className="flex flex-col gap-2">
      {e.status === 'draft' && e.review_state === 'rejected' && e.rejection_reason ? (
        <p
          role="status"
          className="rounded-md border border-line bg-sunken px-3 py-2 text-md text-warn-ink"
        >
          {`Sent back: ${e.rejection_reason}`}
        </p>
      ) : null}
      <div className="flex flex-wrap items-center gap-2">
        {e.status === 'draft' ? (
          <Button
            variant="primary"
            disabled={!ready || step.isPending}
            onClick={() => {
              step.mutate('submit');
            }}
          >
            Submit for review
          </Button>
        ) : null}
        {pending && reviewer ? (
          <>
            <Button
              variant="primary"
              disabled={step.isPending}
              onClick={() => {
                step.mutate('approve');
              }}
            >
              Approve
            </Button>
            <Button
              onClick={() => {
                setRejecting(true);
              }}
            >
              Reject…
            </Button>
          </>
        ) : null}
        <Button
          disabled={!approved || !ready || step.isPending}
          onClick={() => {
            step.mutate('start');
          }}
        >
          Launch test
        </Button>
        <span className="text-xs text-fg-3">
          {pending
            ? 'Waiting for review.'
            : approved
              ? 'Approved.'
              : ready
                ? 'The checklist is complete.'
                : 'Launch opens when the checklist is complete.'}
        </span>
      </div>
      {inReview ? (
        <span className="text-xs text-fg-3">
          {ready ? 'The checklist is complete.' : 'The checklist is not complete.'}
        </span>
      ) : null}
      <ErrorLine message={problem} />
      {rejecting ? (
        <RejectDialog
          experiment={e}
          onClose={() => {
            setRejecting(false);
          }}
        />
      ) : null}
    </div>
  );
}

/**
 * "Ready to launch?" (mockup draft view) with the editors of PRD-08 and ABT-FR-05: each checklist
 * item is a button that opens its editor under it; the review controls follow. The editors are not
 * in the mockup: they reuse its `.sec`, field and button patterns.
 */
export function DraftPanel({ e, checklist }: { e: Experiment; checklist: Checklist | undefined }) {
  const [open, setOpen] = useState<EditorKey | undefined>();
  const close = (): void => {
    setOpen(undefined);
  };
  return (
    <div className="flex flex-col gap-2.5 rounded-lg border border-line bg-surface px-4 py-3.5 shadow-sm">
      <b>Ready to launch?</b>
      {checklist ? (
        <ul aria-label="Launch checklist" className="m-0 flex list-none flex-col p-0">
          {checklist.items.map((item) => {
            const kind = editorFor(item.key);
            return (
              <li
                key={item.key}
                data-key={item.key}
                data-state={item.state}
                className="flex flex-col gap-1.5 border-t border-line py-2 text-md first:border-t-0"
              >
                <div className="flex items-center gap-2.5">
                  <Mark state={item.state} />
                  {kind ? (
                    <button
                      type="button"
                      aria-expanded={open === kind}
                      className="cursor-pointer text-left hover:underline"
                      onClick={() => {
                        setOpen(open === kind ? undefined : kind);
                      }}
                    >
                      {item.label}
                    </button>
                  ) : (
                    <span>{item.label}</span>
                  )}
                  {item.detail ? <span className="text-xs text-fg-3">{item.detail}</span> : null}
                </div>
                {kind && open === kind ? (
                  <DraftEditor kind={kind} e={e} detail={item.detail} onClose={close} />
                ) : null}
              </li>
            );
          })}
        </ul>
      ) : (
        <p role="status" className="text-fg-3">
          Loading the checklist
        </p>
      )}
      <div
        role="group"
        aria-label="More settings"
        className="flex flex-wrap items-center gap-2 border-t border-line pt-2.5 text-xs text-fg-3"
      >
        <span>Also set:</span>
        {MORE.map(([kind, label]) => (
          <Button
            key={kind}
            size="sm"
            variant="ghost"
            aria-expanded={open === kind}
            onClick={() => {
              setOpen(open === kind ? undefined : kind);
            }}
          >
            {label}
          </Button>
        ))}
      </div>
      {open === 'audience' || open === 'price' ? (
        <DraftEditor kind={open} e={e} detail="" onClose={close} />
      ) : null}
      <ReviewBar e={e} checklist={checklist} />
    </div>
  );
}
