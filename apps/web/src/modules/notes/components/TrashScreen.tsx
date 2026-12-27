import { newIdempotencyKey } from '@wrapt/api-client/query';
import { Button } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { guardedMutationFn, useWriteState } from '@/shell/sdk';
import { invalidateNotes } from '../invalidation';
import { restoreNote, trashQuery } from '../requests';
import { daysLeft } from './trash';

/** `/notes/trash`: trashed pages with the days left of the 30 and Restore. */
export function TrashScreen() {
  const list = useQuery(trashQuery());
  const writeState = useWriteState();
  const restore = useMutation({
    mutationFn: guardedMutationFn((vars: { key: string; idempotencyKey: string }) =>
      restoreNote(vars.key, vars.idempotencyKey),
    ),
    onSuccess: () => {
      void invalidateNotes();
    },
  });
  return (
    <div className="flex flex-col gap-4 p-4">
      <div className="flex items-center gap-3">
        <h1 className="flex-1 text-xl font-semibold">Trash</h1>
        <Link to="/notes" className="text-sm text-fg-2 hover:underline">
          Back to notes
        </Link>
      </div>
      <p className="text-sm text-fg-2">Pages are deleted for good after 30 days.</p>
      {list.isPending && <p className="text-md text-fg-2">Loading the trash…</p>}
      {list.isError && (
        <p role="alert" className="text-md text-bad-ink">
          Could not load the trash.
        </p>
      )}
      {list.data && list.data.items.length === 0 && (
        <p className="text-md text-fg-2">The trash is empty.</p>
      )}
      {restore.isError && (
        <p role="alert" className="text-sm text-bad-ink">
          {restore.error.message}
        </p>
      )}
      {list.data && list.data.items.length > 0 && (
        <ul
          aria-label="Trashed pages"
          className="flex flex-col divide-y divide-line rounded-md border border-line-2"
        >
          {list.data.items.map((note) => {
            const left = daysLeft(note.deleted_at);
            return (
              <li key={note.key} className="flex items-center gap-3 px-3 py-2">
                <span className="font-mono text-xs text-fg-2">{note.key}</span>
                <span className="min-w-0 flex-1 truncate text-md">{note.title}</span>
                <span className="text-sm text-fg-2">
                  {String(left)} {left === 1 ? 'day' : 'days'} left
                </span>
                <Button
                  size="sm"
                  disabled={restore.isPending || writeState.disabled}
                  title={writeState.label ?? undefined}
                  onClick={() => {
                    restore.mutate({ key: note.key, idempotencyKey: newIdempotencyKey() });
                  }}
                >
                  Restore
                </Button>
              </li>
            );
          })}
        </ul>
      )}
    </div>
  );
}
