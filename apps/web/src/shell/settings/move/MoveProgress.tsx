import { Button, Icon } from '@wrapt/ui';
import { Check } from 'lucide-react';
import { WriteGate } from '@/shell/states/WriteGate';
import type { MoveAttempt, MoveStep, MoveStepName } from './api';
import { Note, Panel } from './ui';

const TITLES: Readonly<Record<MoveStepName, string>> = {
  freeze: 'Freeze',
  export: 'Export',
  upload: 'Upload',
  restore: 'Restore',
  verify: 'Check keys',
  ready: 'Ready',
};

/** What a step says before and while it runs, when the server sends no detail of its own. */
const TEXT: Readonly<Record<MoveStepName, string>> = {
  freeze: 'Changes are paused and open threads are suspended.',
  export: 'Packing the database and files into one encrypted bundle.',
  upload: 'Sending the bundle to the server.',
  restore: 'The server rebuilds the database and files.',
  verify: 'The server reads every key it received.',
  ready: 'The server has everything.',
};

const NUM =
  'inline-grid size-[22px] flex-none place-items-center rounded-full border text-[11.5px]';

function Bar({ progress }: { progress: MoveStep['progress'] }) {
  if (progress === null || progress === undefined || progress.total <= 0) {
    return (
      <div role="progressbar" aria-label="Working" className="h-1.5 w-full rounded-full bg-sunken">
        <i className="block h-full w-2/5 animate-pulse rounded-full bg-accent motion-reduce:animate-none" />
      </div>
    );
  }
  const pct = Math.min(100, Math.round((progress.done / progress.total) * 100));
  return (
    <div className="flex items-center gap-2.5">
      <div
        role="progressbar"
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={pct}
        className="h-1.5 flex-1 rounded-full bg-sunken"
      >
        <i className="block h-full rounded-full bg-accent" style={{ width: `${String(pct)}%` }} />
      </div>
      <span className="text-[12.5px] text-fg-2">{pct}%</span>
    </div>
  );
}

/** The six steps in order (mockup `mvStepsHtml`): a number, a tick or a bang, and what it does. */
export function MoveSteps({
  steps,
  failure,
}: {
  steps: MoveStep[];
  failure?: MoveAttempt['failure'];
}) {
  return (
    <ol className="m-0 flex list-none flex-col gap-2.5 p-0">
      {steps.map((step, i) => {
        const failed = step.status === 'failed';
        return (
          <li
            key={step.step}
            data-step={step.step}
            data-status={step.status}
            className="flex gap-3 rounded-lg border border-line p-3.5"
          >
            {step.status === 'done' ? (
              <span aria-hidden="true" className={`${NUM} border-good bg-good text-on-glyph`}>
                <Icon icon={Check} size={12} />
              </span>
            ) : failed ? (
              <span aria-hidden="true" className={`${NUM} border-bad bg-bad text-on-glyph`}>
                !
              </span>
            ) : (
              <span aria-hidden="true" className={`${NUM} border-line-2 text-fg-2`}>
                {i + 1}
              </span>
            )}
            <div className="flex min-w-0 flex-1 flex-col gap-2">
              <h4 className="m-0 text-[13.5px] font-medium">
                {TITLES[step.step]}
                <span className="sr-only">
                  {step.status === 'done'
                    ? ', done'
                    : failed
                      ? ', failed'
                      : step.status === 'running'
                        ? ', running'
                        : ', waiting'}
                </span>
              </h4>
              <div className="text-[13px] text-fg-2">{step.detail ?? TEXT[step.step]}</div>
              {step.status === 'running' ? <Bar progress={step.progress} /> : null}
              {failed && failure ? (
                <Note tone="bad">
                  {failure.detail === '' ? 'This step could not finish.' : failure.detail} Nothing
                  changed on this computer.
                </Note>
              ) : null}
            </div>
          </li>
        );
      })}
    </ol>
  );
}

/** "Moving to <address>" with the steps and Cancel the move (mockup `mvMoving`). */
export function MoveProgress({
  attempt,
  busy,
  onCancel,
}: {
  attempt: MoveAttempt;
  busy: boolean;
  onCancel: () => void;
}) {
  const origin = attempt.target?.origin ?? 'the server';
  return (
    <Panel title={`Moving to ${origin}`} hint="Changes are paused until the move finishes.">
      <MoveSteps steps={attempt.steps} />
      <div>
        <WriteGate>
          {(disabled) => (
            <Button disabled={disabled || busy} onClick={onCancel}>
              Cancel the move
            </Button>
          )}
        </WriteGate>
      </div>
    </Panel>
  );
}

/** "The move stopped" with Retry and Cancel the move (mockup `mvFailed`). */
export function MoveFailed({
  attempt,
  busy,
  onRetry,
  onCancel,
}: {
  attempt: MoveAttempt;
  busy: boolean;
  onRetry: () => void;
  onCancel: () => void;
}) {
  const origin = attempt.target?.origin ?? 'the server';
  return (
    <Panel title="The move stopped" hint={`Moving to ${origin}`}>
      <MoveSteps steps={attempt.steps} failure={attempt.failure} />
      {attempt.target_release_pending ? (
        <Note tone="warn">
          The server at {origin} could not be reached. It still holds a fenced copy; it serves
          nothing. Run <code>wrapt-server move discard</code> there to delete it.
        </Note>
      ) : null}
      <div className="flex flex-wrap gap-2">
        <WriteGate>
          {(disabled) => (
            <>
              <Button variant="primary" disabled={disabled || busy} onClick={onRetry}>
                Retry
              </Button>
              <Button disabled={disabled || busy} onClick={onCancel}>
                Cancel the move
              </Button>
            </>
          )}
        </WriteGate>
      </div>
    </Panel>
  );
}
