import type { ReactNode } from 'react';

export type StepState = 'todo' | 'running' | 'done' | 'skipped' | 'failed';

export interface ListedStep {
  id: string;
  title: string;
  state: StepState;
}

export interface StepsProps {
  steps: readonly ListedStep[];
  /** Everything is over: the live line says so. */
  finished: boolean;
  /** "Just me": the list stands closer to the middle. */
  solo: boolean;
  /** What stands under the step that failed. */
  trouble?: ReactNode;
}

/**
 * The list of "Setting up" and nothing else: a tick, a spinner or an empty
 * circle per step, and what the person has to do under the one that failed. The browser and the
 * desktop app draw the same list.
 */
export function Steps({ steps, finished, solo, trouble }: StepsProps) {
  const at = steps.findIndex((s) => s.state === 'running' || s.state === 'failed');
  const current = steps[at];
  return (
    <>
      <p className="sr-only" role="status">
        {finished
          ? 'Done'
          : current === undefined
            ? ''
            : `Step ${String(at + 1)} of ${String(steps.length)}: ${current.title}${current.state === 'failed' ? ', failed' : ''}`}
      </p>
      <ol className={solo ? 'ob3-steps solo' : 'ob3-steps'}>
        {steps.map(({ id, title, state }) => (
          <li
            key={id}
            data-step={id}
            data-state={state}
            className={
              state === 'done' || state === 'skipped' ? 'ok' : state === 'todo' ? '' : 'cur'
            }
            {...(state === 'running' || state === 'failed'
              ? { 'aria-current': 'step' as const }
              : {})}
          >
            <StateMark state={state} />
            <span>{title}</span>
            {state === 'skipped' ? <span className="ob3-pill rec">Later</span> : null}
            {state === 'failed' ? trouble : null}
          </li>
        ))}
      </ol>
    </>
  );
}

/** The mark of a step; the list's live line says the same in words. */
function StateMark({ state }: { state: StepState }) {
  const [kind, text] =
    state === 'done'
      ? ['ok', '✓']
      : state === 'failed'
        ? ['bad', '!']
        : state === 'skipped'
          ? ['no', '–']
          : [state === 'running' ? 'run' : '', ''];
  return (
    <span className={`ob3-m ${kind}`} aria-hidden="true">
      {text}
    </span>
  );
}
