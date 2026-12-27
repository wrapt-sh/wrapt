import { ApiError } from '@wrapt/api-client/query';
import { Button, buttonVariants } from '@wrapt/ui';
import { useRouterState } from '@tanstack/react-router';
import { useCallback, useState, type ReactNode } from 'react';

/** Whether an error asks for a fresh sign-in (`403 step_up_required`, ADR-0009). */
export function isStepUpRequired(error: unknown): boolean {
  return error instanceof ApiError && error.kind === 'step_up_required';
}

/** `/auth/login?step_up=1&return=<where to come back to>` (plan D18). */
export function stepUpHref(returnTo: string): string {
  return `/auth/login?step_up=1&return=${encodeURIComponent(returnTo)}`;
}

/**
 * "Confirm it's you": a sensitive write (token create or revoke, role change) needs a sign-in from
 * the last 15 minutes. The link goes through the server's sign-in and comes back to this very
 * page (path, search and hash); the person then repeats the action. Form input is not carried.
 */
export function StepUpPrompt({
  returnTo,
  onDismiss,
}: {
  /** Defaults to the current location. */
  returnTo?: string;
  onDismiss?: () => void;
}) {
  // The public URL (with the project), so signing in again comes back to the same project.
  const here = useRouterState({ select: (s) => s.location.publicHref });
  const target = stepUpHref(returnTo ?? here);
  return (
    <div
      role="alert"
      aria-labelledby="step-up-title"
      className="flex flex-col items-start gap-2 rounded-md border border-line-2 bg-sunken px-4 py-3"
    >
      <p id="step-up-title" className="text-md font-medium text-fg">
        Confirm it&apos;s you
      </p>
      <p className="text-md text-fg-2">
        This change needs a recent sign-in. Sign in again, and you will come back to this page to
        repeat it.
      </p>
      <div className="flex gap-2">
        <a href={target} className={buttonVariants({ variant: 'primary', size: 'sm' })}>
          Sign in again
        </a>
        {onDismiss && (
          <Button size="sm" onClick={onDismiss}>
            Not now
          </Button>
        )}
      </div>
    </div>
  );
}

export interface StepUp {
  /** Whether a write was refused for want of a recent sign-in. */
  required: boolean;
  /** For a mutation's `onError`: shows the prompt and returns true when `error` is step-up. */
  handle: (error: unknown) => boolean;
  dismiss: () => void;
  /** The prompt, or null; render it where the failed action is. */
  prompt: ReactNode;
}

/** The shared step-up flow (plan D18): `handle` in `onError`, `prompt` in the layout. */
export function useStepUp(returnTo?: string): StepUp {
  const [required, setRequired] = useState(false);
  const handle = useCallback((error: unknown) => {
    if (!isStepUpRequired(error)) return false;
    setRequired(true);
    return true;
  }, []);
  const dismiss = useCallback(() => {
    setRequired(false);
  }, []);
  return {
    required,
    handle,
    dismiss,
    prompt: required ? (
      <StepUpPrompt {...(returnTo === undefined ? {} : { returnTo })} onDismiss={dismiss} />
    ) : null,
  };
}
