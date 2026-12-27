import { Button } from '@wrapt/ui';
import type { ApiError } from '@wrapt/api-client/query';
import { useEffect, useRef } from 'react';

export interface BootErrorProps {
  /** Why bootstrap failed; shapes the sentence, never shown raw. */
  error?: ApiError | undefined;
  /** Runs the boot sequence again. */
  onRetry: () => void;
  /** A retry is running: the button is disabled and says so. */
  retrying?: boolean;
}

function describe(error: ApiError | undefined): string {
  if (error === undefined || error.kind === 'network') {
    return 'The server could not be reached. Check your connection and try again.';
  }
  if (error.kind === 'server' || error.kind === 'rate_limited') {
    return 'The server is having a problem right now. Try again in a moment.';
  }
  return 'The app could not load your account. Try again, and tell an admin if it keeps happening.';
}

/**
 * The screen shown when `GET /api/v1/bootstrap` fails for a reason other than "not signed in".
 * Full screen, the Retry button takes focus; Retry runs the whole boot sequence again.
 */
export function BootError({ error, onRetry, retrying = false }: BootErrorProps) {
  const button = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    button.current?.focus();
  }, []);
  return (
    <div className="fixed inset-0 grid place-items-center bg-bg p-4">
      <div
        role="alert"
        aria-labelledby="boot-error-title"
        aria-describedby="boot-error-body"
        className="flex w-[min(420px,100%)] flex-col gap-3 rounded-md border border-line-2 bg-surface p-5 shadow-md"
      >
        <h1 id="boot-error-title" className="text-lg font-semibold tracking-heading text-fg">
          Wrapt could not start
        </h1>
        <p id="boot-error-body" className="text-md text-fg-2">
          {describe(error)}
        </p>
        <Button
          ref={button}
          variant="primary"
          className="self-start"
          disabled={retrying}
          onClick={onRetry}
        >
          {retrying ? 'Retrying…' : 'Retry'}
        </Button>
      </div>
    </div>
  );
}
