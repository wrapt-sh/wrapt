import { Button, Icon, Pill } from '@wrapt/ui';
import { Check } from 'lucide-react';
import { ButtonLink } from '@/shell/frame/ButtonLink';
import type { SetupStep } from '@/shell/setup/api';
import { copyOf } from '@/shell/setup/copy';
import { stepSection } from '@/shell/setup/destinations';

const MARK = 'inline-grid size-[22px] flex-none place-items-center rounded-full border';

/**
 * One line of the instance checklist (mockup `checklistRow`, `.ob-sum-r`): a mark, the step and
 * what it needs, and the actions its state allows. To do: Open (the Admin screen that finishes it)
 * and Dismiss (not for a required step: the server refuses). Dismissed: Reopen. Done: nothing to
 * press.
 */
export function StepRow({
  step,
  busy,
  onChange,
}: {
  step: SetupStep;
  busy: boolean;
  onChange: (action: 'dismiss' | 'reopen') => void;
}) {
  const title = copyOf(step).title;
  return (
    <div
      data-step={step.id}
      className="flex flex-wrap items-center gap-2.5 border-b border-line py-2 text-[13px] last:border-b-0"
    >
      {step.state === 'done' ? (
        <span aria-hidden="true" className={`${MARK} border-good bg-good text-on-glyph`}>
          <Icon icon={Check} size={12} />
        </span>
      ) : (
        <span aria-hidden="true" className={`${MARK} border-line-2 text-[11.5px] text-fg-2`}>
          {step.state === 'dismissed' ? '–' : ''}
        </span>
      )}
      <div className="flex min-w-[120px] flex-[1_1_160px] flex-col gap-0.5">
        <b className="font-medium">{title}</b>
        <span className="text-[12px] text-fg-2">{step.detail ?? step.description}</span>
      </div>
      <span className="ml-auto inline-flex items-center gap-1.5">
        {step.state === 'done' ? <Pill variant="run">Done</Pill> : null}
        {step.state === 'dismissed' ? (
          <>
            <Pill variant="draft">Dismissed</Pill>
            <Button
              size="sm"
              disabled={busy}
              onClick={() => {
                onChange('reopen');
              }}
            >
              Reopen
            </Button>
          </>
        ) : null}
        {step.state === 'todo' ? (
          <>
            <ButtonLink
              variant="primary"
              size="sm"
              to="/admin/$section"
              params={{ section: stepSection(step.id) }}
            >
              Open
            </ButtonLink>
            {step.required ? null : (
              <Button
                variant="ghost"
                size="sm"
                disabled={busy}
                onClick={() => {
                  onChange('dismiss');
                }}
              >
                Dismiss
              </Button>
            )}
          </>
        ) : null}
      </span>
    </div>
  );
}
