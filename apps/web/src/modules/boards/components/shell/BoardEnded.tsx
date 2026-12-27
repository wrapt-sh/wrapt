import { Link } from '@tanstack/react-router';

const REASONS: Readonly<Record<string, string>> = {
  removed: 'You no longer have access to this board.',
  trashed: 'This board was moved to the trash.',
  not_found: 'This board no longer exists.',
  disabled: 'Boards are switched off for your organisation.',
  unauthenticated: 'Your session ended. Sign in again to keep editing.',
};

/** Over the canvas when the server ended the session: why, and the way back to the list. */
export function BoardEnded({ reason }: { reason: string }) {
  return (
    <div
      role="alert"
      data-slot="board-ended"
      className="absolute inset-0 z-30 grid place-items-center bg-bg/80"
    >
      <div className="flex max-w-sm flex-col gap-2 rounded-lg border border-line bg-surface p-5 text-center shadow-md">
        <p className="text-md font-medium">{REASONS[reason] ?? 'This board was closed.'}</p>
        <Link to="/boards" className="text-sm text-accent-ink underline">
          Back to boards
        </Link>
      </div>
    </div>
  );
}
