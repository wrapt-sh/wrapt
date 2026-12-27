import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { useState } from 'react';
import { useStepUp } from '@/shell/auth/StepUp';
import { useChangeStep } from '@/shell/admin/instance/queries';
import { AuthError } from '@/shell/onboarding/public/AuthCard';
import { useShellServices } from '@/shell/services';
import { copyOf } from '@/shell/setup/copy';
import { stepSection } from '@/shell/setup/destinations';
import { setupChecklistQuery } from '@/shell/setup/queries';
import { writeErrorMessage } from '@/shell/states/write-error';

/**
 * What the Finish setting up word needs (mockup `homeSetup`; Home Focus plan D3, D8): the setup
 * checklist, read for an administrator only, so a member never sends the request. `shown` while
 * steps are still to do: "2 of 5" is the steps done of those done and to do. While the list loads
 * or fails Home has no such word: it does not wait for it.
 */
export function useSetupWord(admin: boolean) {
  const { api } = useShellServices();
  const checklist = useQuery({ ...setupChecklistQuery(api), enabled: admin });
  const view = admin ? checklist.data : undefined;
  const todo = view?.items ?? [];
  return {
    shown: todo.length > 0,
    items: todo,
    progress: view ? `${String(view.done)} of ${String(view.done + view.todo)}` : '',
  };
}
export type SetupWordData = ReturnType<typeof useSetupWord>;

/**
 * Finish setting up, opened from its word (mockup `lpSetupRow`; PRD-00 SHL-FR-147): the setup steps
 * still to do, one line each with its ring, the step and what it needs; the line opens the Admin
 * screen that finishes it, and Dismiss (not for a required step: the server refuses) puts it away.
 * A sensitive change asks to sign in again (step-up), as the Admin checklist does.
 */
export function SetupList({ setup }: { setup: SetupWordData }) {
  const change = useChangeStep();
  const stepUp = useStepUp();
  const [failure, setFailure] = useState<string | undefined>(undefined);
  return (
    <>
      {failure === undefined ? null : (
        <div className="lp-fold-state">
          <AuthError>{failure}</AuthError>
        </div>
      )}
      {stepUp.prompt}
      <ul className="lp-list">
        {setup.items.map((step) => {
          const { title } = copyOf(step);
          const help = step.detail ?? step.description;
          return (
            <li key={step.id} className="lp-it set" data-step={step.id}>
              <Link
                to="/admin/$section"
                params={{ section: stepSection(step.id) }}
                className="lp-it-m"
                title={`${title}. ${help}`}
              >
                <span aria-hidden="true" className="lp-todo" />
                <span className="lp-it-w">
                  <span className="lp-it-t">{title}</span>
                  <span className="lp-it-s">{help}</span>
                </span>
                <span className="lp-it-v">Open</span>
              </Link>
              {step.required ? null : (
                <span className="lp-it-a">
                  <Button
                    variant="ghost"
                    size="sm"
                    disabled={change.isPending}
                    aria-label={`Dismiss: ${title}`}
                    title="Dismiss"
                    onClick={() => {
                      setFailure(undefined);
                      change.mutate(
                        { step, action: 'dismiss' },
                        {
                          onSuccess: () => {
                            stepUp.dismiss();
                          },
                          onError: (error) => {
                            if (stepUp.handle(error)) return;
                            setFailure(writeErrorMessage(error, `dismiss ${title}`));
                          },
                        },
                      );
                    }}
                  >
                    Dismiss
                  </Button>
                </span>
              )}
            </li>
          );
        })}
      </ul>
      <p className="lp-none">Only administrators see this.</p>
    </>
  );
}
