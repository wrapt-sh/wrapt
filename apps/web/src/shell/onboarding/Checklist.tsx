import { Icon } from '@wrapt/ui';
import { Info } from 'lucide-react';
import { AuthButton, AuthButtons, AuthCard, AuthFine, AuthText } from './public/AuthCard';
import {
  CHECKLIST_COPY,
  introLabel,
  progressLabel,
  STEP_COPY,
  stepProviderName,
  stepWaitsFor,
} from './copy';
import { ChecklistStep, isStepDone, isStepSettled } from './ChecklistStep';
import type { OnboardingStep, OnboardingStepId, OnboardingView } from './types';

export interface ChecklistProps {
  view: OnboardingView;
  /** Error notes by step id (an OAuth return, a failed connect). */
  errors?: Readonly<Record<string, string>>;
  /** The step ids the last Continue found missing (`409 onboarding_incomplete`). */
  missing?: readonly OnboardingStepId[];
  /** Disables the buttons while a write is in flight or writes are blocked. */
  busy?: boolean;
  onAction: (step: OnboardingStep) => void;
  /** Step ids the person skipped (an optional step the person said "not now" to). */
  skipped?: readonly string[];
  onSkip?: (step: OnboardingStep) => void;
  onTick: (step: OnboardingStep, done: boolean) => void;
  onContinue: () => void;
}

/**
 * The first-run checklist (mockup `obChecklist`), drawn from the server's step list: the copy is
 * keyed by step id, a step this build does not know is drawn from the server's title, description,
 * `kind` and `provider`. A step that waits for another (the copy's `waitsFor`, the server's `waits_for`) waits only while
 * that step is listed as required and not settled: optional, skipped, unavailable or absent frees it (SHL-FR-126,
 * OS6e). Skip shows on optional steps only.
 */
export function Checklist({
  view,
  errors = {},
  missing = [],
  busy = false,
  skipped = [],
  onSkip,
  onAction,
  onTick,
  onContinue,
}: ChecklistProps) {
  const required = view.steps.filter((s) => s.required);
  const done = required.filter(isStepDone).length;
  const total = required.length;
  /** The step waited for, while it is required and not settled. */
  const blocker = (step: OnboardingStep): OnboardingStep | undefined => {
    const id = stepWaitsFor(step);
    const waited = id === undefined ? undefined : view.steps.find((s) => s.id === id);
    return waited?.required === true && !isStepSettled(waited) ? waited : undefined;
  };
  const missingTitles = missing.map((id) => view.steps.find((s) => s.id === id)?.title ?? id);
  return (
    <AuthCard wide>
      <AuthText title={CHECKLIST_COPY.title}>{introLabel(total)}</AuthText>
      <div className="flex flex-col gap-1.5 text-[12.5px] font-medium">
        <span>{progressLabel(done, total)}</span>
        <div
          role="progressbar"
          aria-label="Required steps"
          aria-valuemin={0}
          aria-valuemax={total === 0 ? 1 : total}
          aria-valuenow={total === 0 ? 1 : done}
          className="h-1 overflow-hidden rounded-full bg-line"
        >
          <span
            className="block h-full rounded-[inherit] bg-accent transition-[width] duration-200"
            style={{ width: `${String(total === 0 ? 100 : Math.round((done / total) * 100))}%` }}
          />
        </div>
      </div>
      <ol className="m-0 flex list-none flex-col gap-2.5 p-0">
        {view.steps.map((step, index) => {
          const copy = STEP_COPY[step.id];
          const error = errors[step.id];
          const blocking = blocker(step);
          return (
            <ChecklistStep
              key={step.id}
              number={index + 1}
              step={step}
              copy={copy}
              locked={blocking !== undefined}
              {...(blocking ? { waitName: stepProviderName(blocking) } : {})}
              error={error}
              disabled={busy}
              skipped={skipped.includes(step.id)}
              {...(onSkip
                ? {
                    onSkip: () => {
                      onSkip(step);
                    },
                  }
                : {})}
              onAction={() => {
                onAction(step);
              }}
              onTick={(value) => {
                onTick(step, value);
              }}
            />
          );
        })}
      </ol>
      {missingTitles.length > 0 && (
        <div
          role="alert"
          className="flex items-start gap-2 rounded-[7px] bg-[color-mix(in_oklab,var(--bad)_10%,var(--surface))] px-3 py-[9px] text-[12.5px]"
        >
          <Icon icon={Info} size={14} className="mt-px flex-none text-bad-ink" />
          <span>Finish the required steps first: {missingTitles.join(', ')}.</span>
        </div>
      )}
      <AuthButtons>
        <AuthButton disabled={!view.can_complete || busy} onClick={onContinue}>
          {CHECKLIST_COPY.continue}
        </AuthButton>
      </AuthButtons>
      {!view.can_complete && <AuthFine>{CHECKLIST_COPY.continueFine}</AuthFine>}
    </AuthCard>
  );
}
