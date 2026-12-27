import { Button } from '@wrapt/ui';
import { useMatch, useRouter, type ErrorComponentProps } from '@tanstack/react-router';

/** Error view for one route or module; the frame around it keeps working. */
export function RouteError({ error, reset }: ErrorComponentProps) {
  const router = useRouter();
  // The match whose error boundary rendered this view; only its loader should re-run.
  const match = useMatch({ strict: false });
  return (
    <div role="alert" className="flex flex-col items-start gap-3 p-6">
      <h2 className="text-lg font-semibold">This page hit a problem</h2>
      <p className="text-md text-fg-2">{error instanceof Error ? error.message : String(error)}</p>
      <Button
        onClick={() => {
          // reset() clears the error boundary (render errors); invalidate() re-runs this match's loader.
          reset();
          void router.invalidate({ filter: (m) => m.id === match.id });
        }}
      >
        Try again
      </Button>
    </div>
  );
}
