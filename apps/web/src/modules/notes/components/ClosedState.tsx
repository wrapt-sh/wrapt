import { Button } from '@wrapt/ui';

export type ClosedReason = 'trashed' | 'removed' | 'not_found' | 'disabled' | 'unauthenticated';

const TEXT: Record<ClosedReason, string> = {
  trashed: 'This page is in the trash',
  removed: 'You no longer have access to this page',
  not_found: 'This page no longer exists',
  disabled: 'Notes is turned off',
  unauthenticated: 'Your session has ended. Signing you in again…',
};

/** The page body's replacement when the page ended (D9). */
export function ClosedState({
  reason,
  unsaved = false,
  restore,
}: {
  reason: string;
  /** Frames were unacknowledged when the page closed. */
  unsaved?: boolean;
  /** Set when the person may restore a trashed page. */
  restore?: { onClick: () => void; disabled: boolean; title?: string };
}) {
  const text = reason in TEXT ? TEXT[reason as ClosedReason] : 'This page can no longer be edited';
  return (
    <div
      role="status"
      className="flex flex-col gap-2 rounded-md border border-line-2 bg-sunken px-3 py-2 text-md"
    >
      <div className="flex items-center gap-3">
        <span className="flex-1 font-medium">{text}</span>
        {reason === 'trashed' && restore && (
          <Button
            size="sm"
            disabled={restore.disabled}
            {...(restore.title ? { title: restore.title } : {})}
            onClick={restore.onClick}
          >
            Restore
          </Button>
        )}
      </div>
      {unsaved && (
        <p className="text-sm text-fg-2">
          Changes you made in the last few seconds were not saved.
        </p>
      )}
    </div>
  );
}
