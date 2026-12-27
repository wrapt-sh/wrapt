import { toApiError } from '@wrapt/api-client/query';
import { Button } from '@wrapt/ui';

/** A panel's failed read (ADR-0025): what failed, and Retry; never an empty panel. */
export function PanelError({
  what,
  error,
  onRetry,
}: {
  what: string;
  error: unknown;
  onRetry: () => void;
}) {
  const detail = toApiError(error).message;
  return (
    <div role="alert" className="flex flex-wrap items-center gap-2 text-md text-bad-ink">
      {detail === '' ? `${what} could not be loaded.` : `${what} could not be loaded: ${detail}`}
      <Button size="sm" onClick={onRetry}>
        Retry
      </Button>
    </div>
  );
}
