import { useState } from 'react';
import type { StepUp } from '@/shell/auth/StepUp';
import type { SetupStep } from '@/shell/setup/api';
import { copyOf } from '@/shell/setup/copy';
import { AuthError } from '@/shell/onboarding/public/AuthCard';
import { writeErrorMessage } from '@/shell/states/write-error';
import { Panel } from '../system/shared';
import { useChangeStep } from './queries';
import { StepRow } from './StepRow';

/**
 * The checklist of Admin > Instance (mockup `instanceBody`): every setup step but the
 * administrator (done first in setup), with its state. Dismiss and Reopen call the
 * server and the list is read again; a refusal is shown under the header, and a change that needs
 * a recent sign-in shows the shared prompt.
 */
export function ChecklistList({ steps, stepUp }: { steps: readonly SetupStep[]; stepUp: StepUp }) {
  const change = useChangeStep();
  const [failure, setFailure] = useState<string | undefined>(undefined);
  const shown = steps.filter((s) => s.id !== 'admin');
  const todo = shown.filter((s) => s.state === 'todo').length;

  return (
    <Panel title="Checklist" tools={<span className="text-sm text-fg-2">{todo} to do</span>}>
      {failure === undefined ? null : (
        <div className="px-3.5 pt-3">
          <AuthError>{failure}</AuthError>
        </div>
      )}
      <div className="flex flex-col px-3.5 pb-1.5">
        {shown.map((step) => (
          <StepRow
            key={step.id}
            step={step}
            busy={change.isPending}
            onChange={(action) => {
              setFailure(undefined);
              change.mutate(
                { step, action },
                {
                  onSuccess: () => {
                    stepUp.dismiss();
                  },
                  onError: (error) => {
                    if (stepUp.handle(error)) return;
                    setFailure(writeErrorMessage(error, `${action} ${copyOf(step).title}`));
                  },
                },
              );
            }}
          />
        ))}
      </div>
    </Panel>
  );
}
