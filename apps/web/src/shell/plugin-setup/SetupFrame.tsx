import { useEffect, useRef, useState, type ReactNode } from 'react';
import { writeErrorMessage } from '@/shell/states/write-error';
import { Nav } from '../setup/look/Shell';
import type { ModuleSetupProps } from '../sdk/manifest';
import { reloadPage } from './reload';
import { forgetStep, rememberedStep, rememberStep } from './resume';
import '../setup/look/setup.css';
import './plugin-setup.css';

/** One question of a module's setup. */
export interface SetupStep {
  id: string;
  /** What it is about, for its dot. */
  label: string;
  /** The heading (`SetupHead`) and the question. */
  content: ReactNode;
  /** Which of its questions the step shows, when it has several: a change counts as a new step. */
  view?: string;
  /** The main button; `Continue` when absent. */
  next?: string;
  /** The question has no answer yet, so the main button waits. */
  waiting?: boolean;
  /**
   * Saves the answer when the step is left. While it fails the step stays open and says why.
   * `reload`: the answer changed what the person may see, so the page loads again and the setup
   * goes on at the next question.
   */
  onNext?: () => Promise<unknown>;
  /**
   * What failed, in words; a general sentence when it returns undefined, nothing when it returns
   * null (the step says it itself).
   */
  describe?: (error: unknown) => string | null | undefined;
  /** Leaves this one question open and goes on ("Connect later"), instead of "Skip for now". */
  later?: string;
}

export interface SetupFrameProps extends Pick<ModuleSetupProps, 'again' | 'onEnd'> {
  /** What is being set up, for a screen reader. */
  title: string;
  /** The steps for the answers so far; the last one ends the setup. */
  steps: readonly SetupStep[];
}

/**
 * The frame of every module's setup (PRD-15 section 5.5; mockup `plugin-setup.js` `psView`): one
 * question at a time, Back, the main button, "Skip for now" and the dots. It has the look of the
 * main setup (ADR-0130 section 14) and stands inside the module's page. The module brings the
 * steps and saves each answer; the shell records how the setup ended.
 */
export function SetupFrame({ title, steps, again, onEnd }: SetupFrameProps) {
  const [current, setCurrent] = useState(() => rememberedStep() ?? steps[0]?.id);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const root = useRef<HTMLElement>(null);
  const latest = useRef(steps);
  useEffect(() => {
    latest.current = steps;
  });
  // An answer may take the open step away (typed values need no Stripe): the first one is shown.
  const at = Math.max(
    0,
    steps.findIndex((s) => s.id === current),
  );
  const step = steps[at];
  const id = step?.id;
  const view = id === undefined ? undefined : `${id}/${step?.view ?? ''}`;

  useEffect(() => {
    if (id !== undefined) rememberStep(id);
  }, [id]);
  useEffect(() => forgetStep, []);

  const shown = useRef(view);
  useEffect(() => {
    // The first question leaves the focus where the browser put it.
    if (shown.current === view) return;
    shown.current = view;
    const field = root.current?.querySelector<HTMLElement>('[data-first-field]');
    (field ?? root.current)?.focus({ preventScroll: true });
    // The page itself scrolls on a small screen, its content on a large one.
    for (const scroller of [document.getElementById('main'), document.scrollingElement])
      if (scroller) scroller.scrollTop = 0;
  }, [view]);

  if (step === undefined) return null;
  const last = at === steps.length - 1;
  const go = (to: string | undefined) => {
    setProblem(null);
    setCurrent(to);
  };
  const run = async (work: () => Promise<unknown>) => {
    if (busy) return;
    setBusy(true);
    setProblem(null);
    try {
      await work();
    } catch (error) {
      const words = step.describe?.(error);
      setProblem(words === undefined ? writeErrorMessage(error, 'save this') : words);
    } finally {
      setBusy(false);
    }
  };
  const following = () => {
    // The answer that was just saved may have changed what comes next.
    const now = latest.current;
    return now[now.findIndex((s) => s.id === step.id) + 1]?.id;
  };
  const forward = () => {
    go(following());
  };
  const next = () =>
    run(async () => {
      const outcome = await step.onNext?.();
      if (outcome === 'reload') {
        rememberStep(following() ?? step.id);
        await reloadPage();
      } else if (last) await onEnd('done');
      else forward();
    });

  return (
    <section
      ref={root}
      tabIndex={-1}
      aria-label={`Set up ${title}`}
      className="ob3 ob3-root ob3-ps"
      style={
        {
          '--p': (steps.length > 1 ? at / (steps.length - 1) : 1).toFixed(2),
        } as React.CSSProperties
      }
      data-step={step.id}
    >
      <form
        className="ob3-page"
        noValidate
        onSubmit={(event) => {
          event.preventDefault();
          if (step.waiting !== true) void next();
        }}
      >
        {step.content}
        {problem === null ? null : (
          <p className="ob3-line bad" role="alert">
            {problem}
          </p>
        )}
        <Nav
          onBack={
            at === 0 || busy
              ? undefined
              : () => {
                  go(steps[at - 1]?.id);
                }
          }
          next={step.next ?? 'Continue'}
          disabled={busy || step.waiting === true}
          skip={
            last
              ? null
              : step.later !== undefined
                ? { label: step.later, onSkip: forward }
                : {
                    label: again ? 'Close' : 'Skip for now',
                    onSkip: () => {
                      void run(() => onEnd('skipped'));
                    },
                  }
          }
          dots={{
            always: true,
            current: step.id,
            // Only what was answered opens from its dot: going on saves an answer, a dot does not.
            items: steps.map((s, i) => ({ id: s.id, label: s.label, visited: i < at })),
            onGo: go,
          }}
        />
      </form>
    </section>
  );
}
