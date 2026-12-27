import { newIdempotencyKey } from '@wrapt/api-client/query';
import { useMutation } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { guardedMutationFn, notify, useWriteState } from '@/shell/sdk';
import { invalidateNotes } from './invalidation';
import { createNote, createSpace, moveNote, restoreNote, trashNote } from './requests';
import { errorDetail } from './errors';
import { useTreeUi } from './tree-state';
import type { CreateNote, CreateSpaceBody, MoveNote, Note, Space } from './types';

/*
 * The writes of the Notes screens (WK2b D5 to D8). Each user action makes one `Idempotency-Key`
 * and puts it in the mutation's variables, so a retry of the same action reuses it and a second
 * action gets its own. Every send goes through the SDK's write guard (offline and read-only
 * maintenance refuse it with the reason). Refusals without a form of their own become notices.
 */

export function useNoteActions() {
  const navigate = useNavigate();
  const writeState = useWriteState();
  const treeUi = useTreeUi();

  /** The tree, the lists and the pages: a write may have changed any of them. */
  const refresh = (): void => {
    void invalidateNotes();
  };
  const fail = (title: string) => (error: unknown) => {
    notify({ title, description: errorDetail(error, 'Try again.') });
  };

  const create = useMutation<Note, Error, { body: CreateNote; idempotencyKey: string }>({
    mutationFn: guardedMutationFn((vars: { body: CreateNote; idempotencyKey: string }) =>
      createNote(vars.body, vars.idempotencyKey),
    ),
    onSuccess: (note: Note) => {
      refresh();
      // The opened page selects its title for typing (once).
      treeUi.update((previous) => ({ ...previous, newPageKey: note.key }));
      void navigate({ to: '/notes/$key', params: { key: note.key } });
    },
  });

  // A page made from the editor's "Page" block: the author stays on the page that holds the link.
  const child = useMutation<Note, Error, { body: CreateNote; idempotencyKey: string }>({
    mutationFn: guardedMutationFn((vars: { body: CreateNote; idempotencyKey: string }) =>
      createNote(vars.body, vars.idempotencyKey),
    ),
    onSuccess: refresh,
  });

  const restore = useMutation<Note, Error, { key: string; idempotencyKey: string }>({
    mutationFn: guardedMutationFn((vars: { key: string; idempotencyKey: string }) =>
      restoreNote(vars.key, vars.idempotencyKey),
    ),
    onSuccess: refresh,
  });

  const trash = useMutation<unknown, Error, { key: string; idempotencyKey: string }>({
    mutationFn: guardedMutationFn((vars: { key: string; idempotencyKey: string }) =>
      trashNote(vars.key, vars.idempotencyKey),
    ),
    onSuccess: (_data, vars) => {
      refresh();
      notify({
        title: 'Moved to trash',
        description: 'Pages stay in the trash for 30 days.',
        action: {
          label: 'Undo',
          onClick: () => {
            // The inverse mutation of ADR-0021 section 3: restore the page, never a delayed send.
            // It does not use the hook's mutation, so it still runs after this screen unmounted.
            guardedMutationFn((key: string) => restoreNote(key, newIdempotencyKey()))(
              vars.key,
            ).then(refresh, fail('Could not restore the page'));
          },
        },
      });
    },
    onError: fail('Could not move the page to the trash'),
  });

  const move = useMutation<Note, Error, { key: string; body: MoveNote; idempotencyKey: string }>({
    mutationFn: guardedMutationFn((vars: { key: string; body: MoveNote; idempotencyKey: string }) =>
      moveNote(vars.key, vars.body, vars.idempotencyKey),
    ),
    onSuccess: refresh,
  });

  const space = useMutation<Space, Error, { body: CreateSpaceBody; idempotencyKey: string }>({
    mutationFn: guardedMutationFn((vars: { body: CreateSpaceBody; idempotencyKey: string }) =>
      createSpace(vars.body, vars.idempotencyKey),
    ),
    onSuccess: () => {
      refresh();
    },
  });

  return {
    writeState,
    /** Creates a page and opens it; `onError` replaces the default notice. */
    createPage: (body: CreateNote, onError?: (error: unknown) => void) => {
      create.mutate(
        { body, idempotencyKey: newIdempotencyKey() },
        { onError: onError ?? fail('Could not create the page') },
      );
    },
    createPending: create.isPending,
    /** Creates a page without opening it and resolves with it; errors become a notice and `null`. */
    createChildPage: async (body: CreateNote): Promise<Note | null> => {
      try {
        return await child.mutateAsync({ body, idempotencyKey: newIdempotencyKey() });
      } catch (error) {
        fail('Could not create the page')(error);
        return null;
      }
    },
    trashPage: (key: string) => {
      trash.mutate({ key, idempotencyKey: newIdempotencyKey() });
    },
    restorePage: (key: string, onSuccess?: () => void) => {
      restore.mutate(
        { key, idempotencyKey: newIdempotencyKey() },
        { onError: fail('Could not restore the page'), ...(onSuccess ? { onSuccess } : {}) },
      );
    },
    restorePending: restore.isPending,
    /** The dialog's move, with its own error handling; one key per call. */
    movePage: move.mutate,
    moveMutation: move,
    /** Move up and Move down: errors become notices. */
    nudgePage: (key: string, body: MoveNote) => {
      move.mutate(
        { key, body, idempotencyKey: newIdempotencyKey() },
        { onError: fail('Could not move the page') },
      );
    },
    createSpaceMutation: space,
    refresh,
  };
}
