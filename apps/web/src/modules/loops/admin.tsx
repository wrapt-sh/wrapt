import { ApiError, newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import { Button, Textarea, buttonVariants } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useRouterState } from '@tanstack/react-router';
import { useState } from 'react';
import { useWriteState } from '@/shell/sdk';
import { invalidateLoopDefinitions } from './invalidation';
import { freezeLoops, loopListQuery, unfreezeLoops } from './requests';
import type { FreezeResult } from './types';

/*
 * Admin > Loops (D13, PRD-00 SHL-FR-92): the kill switch for every loop. Freezing pauses all
 * active loops with the cause `frozen`; unfreezing resumes the ones that cause paused. Both need an
 * admin who signed in recently (ADR-0009), so a `step_up_required` answer links to the step-up
 * sign-in and back to this page.
 */

const NOTE_LIMIT = 500;

const plural = (n: number, one: string, many: string): string =>
  `${String(n)} ${n === 1 ? one : many}`;

/** `/auth/login?step_up=1&return=<this page>` (ADR-0009). */
const stepUpHref = (returnTo: string): string =>
  `/auth/login?step_up=1&return=${encodeURIComponent(returnTo)}`;

const isStepUp = (error: unknown): boolean =>
  error instanceof ApiError && error.kind === 'step_up_required';

function useFrozenCount(): { count: number | undefined; failed: boolean } {
  // Freeze spans every project, so the count does too; with no project the server answers 422.
  const query = useQuery(loopListQuery('all'));
  if (query.data === undefined) return { count: undefined, failed: query.isError };
  const count = query.data.items.filter(
    (loop) => loop.status === 'paused' && loop.paused?.cause === 'frozen',
  ).length;
  return { count, failed: false };
}

type Outcome =
  | { kind: 'idle' }
  | { kind: 'done'; text: string }
  | { kind: 'step_up' }
  | { kind: 'failed'; text: string };

function describeFailure(error: unknown): string {
  const api = toApiError(error);
  if (api.kind === 'forbidden') return 'Only an admin can freeze or unfreeze loops.';
  return 'The change did not go through. Try again.';
}

export function LoopsAdminSection() {
  const here = useRouterState({ select: (s) => s.location.href });
  const write = useWriteState();
  const { count, failed } = useFrozenCount();
  const [note, setNote] = useState('');
  const [busy, setBusy] = useState(false);
  const [outcome, setOutcome] = useState<Outcome>({ kind: 'idle' });

  const run = async (
    send: () => Promise<FreezeResult>,
    done: (changed: number) => string,
  ): Promise<void> => {
    setBusy(true);
    setOutcome({ kind: 'idle' });
    try {
      const result = await send();
      setOutcome({ kind: 'done', text: done(result.changed) });
      await invalidateLoopDefinitions();
    } catch (error) {
      setOutcome(
        isStepUp(error) ? { kind: 'step_up' } : { kind: 'failed', text: describeFailure(error) },
      );
    } finally {
      setBusy(false);
    }
  };

  const freeze = (): Promise<void> => {
    const key = newIdempotencyKey();
    return run(
      () => freezeLoops(note.trim() === '' ? undefined : note.trim(), key),
      (changed) => `Froze ${plural(changed, 'loop', 'loops')}.`,
    );
  };
  const unfreeze = (): Promise<void> => {
    const key = newIdempotencyKey();
    return run(
      () => unfreezeLoops(key),
      (changed) => `Unfroze ${plural(changed, 'loop', 'loops')}.`,
    );
  };

  const disabled = busy || write.disabled;
  const frozenText =
    count === undefined
      ? failed
        ? 'Could not load the loops.'
        : 'Loading…'
      : count === 0
        ? 'No loops are frozen'
        : `${plural(count, 'loop is', 'loops are')} frozen`;

  return (
    <section aria-label="Loops" className="flex flex-col gap-4">
      <div className="flex flex-col gap-1">
        <h2 className="text-xl font-semibold">Loops</h2>
        <p className="max-w-prose text-md text-fg-2">
          Freezing pauses every active loop at once, for example while you check what a loop did.
          Unfreezing resumes the loops the freeze paused. Both need a sign-in from the last 15
          minutes.
        </p>
      </div>
      <p className="text-md font-medium">{frozenText}</p>
      {outcome.kind === 'step_up' && (
        <div
          role="alert"
          className="flex flex-col items-start gap-2 rounded-md border border-line-2 bg-sunken px-4 py-3"
        >
          <p className="text-md font-medium text-fg">Confirm it&apos;s you</p>
          <p className="text-md text-fg-2">
            This change needs a recent sign-in. Sign in again, and you will come back to this page
            to repeat it.
          </p>
          <a href={stepUpHref(here)} className={buttonVariants({ variant: 'primary', size: 'sm' })}>
            Sign in again
          </a>
        </div>
      )}
      {outcome.kind === 'failed' && (
        <p role="alert" className="text-sm text-bad-ink">
          {outcome.text}
        </p>
      )}
      {outcome.kind === 'done' && (
        <p role="status" className="text-sm text-fg-2">
          {outcome.text}
        </p>
      )}
      <div className="flex max-w-xl flex-col gap-2">
        <label htmlFor="loops-freeze-note" className="text-sm font-medium">
          Note
        </label>
        <Textarea
          id="loops-freeze-note"
          rows={2}
          maxLength={NOTE_LIMIT}
          placeholder="Why, shown on every paused loop (optional)"
          value={note}
          onChange={(event) => {
            setNote(event.target.value);
          }}
        />
        <div className="flex flex-wrap items-center gap-2">
          <Button variant="primary" size="sm" disabled={disabled} onClick={() => void freeze()}>
            Freeze loops
          </Button>
          {count !== undefined && count > 0 && (
            <Button size="sm" disabled={disabled} onClick={() => void unfreeze()}>
              Unfreeze
            </Button>
          )}
        </div>
      </div>
    </section>
  );
}
