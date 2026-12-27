import { Button, Icon, Pill } from '@wrapt/ui';
import { Check, Info, KeyRound } from 'lucide-react';
import { reasonMessage } from '@/shell/integrations/format';
import { StatusPill } from '@/shell/integrations/StatusPill';
import {
  CHECKLIST_COPY,
  stepActionLabels,
  stepHint,
  stepProviderName,
  stepWaitsFor,
  waitFirstLabel,
  type StepCopy,
} from './copy';
import type { OnboardingStep } from './types';

/** Connected or ticked: the step counts as done. */
export const isStepDone = (step: OnboardingStep) =>
  step.status === 'connected' || step.status === 'done';

/** Nothing to do for the person here: done, or the provider is not available on this server. */
export const isStepSettled = (step: OnboardingStep) =>
  isStepDone(step) || step.status === 'unavailable';

/** The mockup's `.tag` (Optional, permission names). */
const TAG =
  'inline-flex h-5 items-center rounded-[5px] bg-sunken px-2 text-xs text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]';

/** The status pill of a provider step; an optional step (Granola, GitHub) has none while to do. */
function StepStatus({
  step,
  optional,
  connectedLabel,
}: {
  step: OnboardingStep;
  optional: boolean;
  connectedLabel?: string | undefined;
}) {
  switch (step.status) {
    case 'unavailable':
      return <Pill variant="draft">Not available here</Pill>;
    case 'todo':
      return optional ? null : <Pill variant="draft">To do</Pill>;
    case 'needs_reconnect':
      return <StatusPill badge={{ tone: 'reauth', label: 'Needs reconnect' }} />;
    case 'connected':
      return (
        <StatusPill
          badge={{
            tone: 'run',
            label: connectedLabel ?? (step.account ? `Connected as ${step.account}` : 'Connected'),
          }}
        />
      );
    default:
      return null;
  }
}

/** The mockup's `.conn-note.bad`. */
function StepNote({ children }: { children: string }) {
  return (
    <div
      role="alert"
      className="flex items-start gap-2 rounded-[7px] bg-[color-mix(in_oklab,var(--bad)_10%,var(--surface))] px-3 py-[9px] text-[12.5px]"
    >
      <Icon icon={Info} size={14} className="mt-px flex-none text-bad-ink" />
      <span>{children}</span>
    </div>
  );
}

export interface ChecklistStepProps {
  /** 1-based position in the server's list. */
  number: number;
  step: OnboardingStep;
  /** Client copy for this step id; absent for a step this build does not know (drawn from the server). */
  copy: StepCopy | undefined;
  /** Waiting for an earlier step (the one the copy or the server names). */
  locked: boolean;
  /** The name of the step waited for, for the note under a locked step. */
  waitName?: string;
  /** A local error (an OAuth return, a failed connect); wins over the server's `reason`. */
  error: string | undefined;
  /** Connect, Reconnect or Add key. */
  onAction: () => void;
  /** The person chose Skip for this step earlier. */
  skipped?: boolean;
  /** Skip: "not now" for an optional (not required) step; client-side only. */
  onSkip?: () => void;
  /** Granola: done or undone. */
  onTick: (done: boolean) => void;
  /** Disables the buttons while a write is in flight or writes are blocked. */
  disabled?: boolean;
}

/**
 * One step of the checklist (mockup `obStep`). A step that waits for another is not dimmed as a
 * whole, as the mockup's `.ob-step.off` does (opacity .6 pushes the text below the 4.5:1 contrast
 * axe requires): its number sits on a sunken ground, its button is disabled and the note says
 * what it waits for.
 */
export function ChecklistStep({
  number,
  step,
  copy,
  locked,
  waitName = 'the earlier step',
  error,
  onAction,
  onTick,
  skipped = false,
  onSkip,
  disabled = false,
}: ChecklistStepProps) {
  const done = isStepDone(step);
  const settled = isStepSettled(step);
  const reason =
    !done && step.reason
      ? reasonMessage(step.reason, stepProviderName(step), '') || undefined
      : undefined;
  const note = error ?? reason;
  // A step without copy is drawn from the server: a connection step connects its `provider`, a
  // self-report step is ticked done.
  const action =
    copy === undefined
      ? step.kind === 'connection' && typeof step.provider === 'string'
        ? stepActionLabels(step)
        : undefined
      : copy.action;
  const tickable =
    copy === undefined
      ? step.kind === 'self_report'
      : copy.optional === true && copy.connects === undefined && !copy.action;
  const description = copy?.description ?? step.description;
  const optional = !step.required && step.status !== 'unavailable';
  const canSkip = !step.required && !done && !settled && !skipped && onSkip !== undefined;
  const waitsFor = stepWaitsFor(step);
  const hint = stepHint(step);
  const actionLabel =
    step.status === 'needs_reconnect' && action?.reconnect && waitsFor === undefined
      ? action.reconnect
      : action?.label;
  return (
    <li className="flex gap-3 rounded-lg border border-line p-3.5" data-step={step.id}>
      <span
        aria-hidden="true"
        className={`inline-grid size-[22px] flex-none place-items-center rounded-full border text-[11.5px] font-semibold ${
          done
            ? 'border-good bg-good text-white'
            : `${locked ? 'border-line bg-sunken' : 'border-line-2'} text-fg-2`
        }`}
      >
        {done ? <Icon icon={Check} size={14} /> : number}
      </span>
      <div className="flex min-w-0 flex-1 flex-col gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <h2 className="text-[13.5px] font-semibold">{step.title}</h2>
          {optional && <span className={TAG}>{CHECKLIST_COPY.optional}</span>}
          <StepStatus step={step} optional={!step.required} connectedLabel={copy?.connectedLabel} />
          {skipped && !done && !settled && <Pill variant="draft">{CHECKLIST_COPY.skipped}</Pill>}
        </div>
        {description && <div className="text-fg-2">{description}</div>}
        {copy?.scopes && (
          <div className="flex flex-wrap gap-1.25">
            {copy.scopes.map((scope) => (
              <span key={scope} className={`${TAG} font-mono text-[11px]`}>
                {scope}
              </span>
            ))}
          </div>
        )}
        {copy?.note && <div className="text-xs text-fg-3">{copy.note}</div>}
        {waitsFor !== undefined && locked && (
          <div className="text-xs text-fg-3">{waitFirstLabel(waitName)}</div>
        )}
        {note && <StepNote>{note}</StepNote>}
        {tickable ? (
          <div className="flex flex-wrap items-center gap-2">
            <Button
              size="sm"
              disabled={disabled}
              onClick={() => {
                onTick(!done);
              }}
            >
              {done ? CHECKLIST_COPY.granolaUndo : CHECKLIST_COPY.granolaDone}
            </Button>
            {canSkip && (
              <Button variant="ghost" size="sm" disabled={disabled} onClick={onSkip}>
                {CHECKLIST_COPY.skip}
              </Button>
            )}
          </div>
        ) : (
          action &&
          !settled && (
            <>
              <div className="flex flex-wrap items-center gap-2">
                <Button
                  variant={step.required ? 'primary' : 'default'}
                  size="sm"
                  disabled={locked || disabled}
                  onClick={onAction}
                >
                  {step.icon === 'key' && <Icon icon={KeyRound} size={14} />}
                  {actionLabel}
                </Button>
                {canSkip && (
                  <Button variant="ghost" size="sm" disabled={disabled} onClick={onSkip}>
                    {CHECKLIST_COPY.skip}
                  </Button>
                )}
                {hint && !step.required && <span className="text-xs text-fg-3">{hint}</span>}
              </div>
              {hint && step.required && <div className="text-xs text-fg-3">{hint}</div>}
            </>
          )
        )}
      </div>
    </li>
  );
}
