import { newIdempotencyKey } from '@wrapt/api-client/query';
import { useMutation } from '@tanstack/react-query';
import { guardedMutationFn, notify } from '@/shell/sdk';
import { invalidateBoardData } from './invalidation';
import { errorDetail } from './errors';
import { folderDeletedText } from './list-model';
import { createFolder, deleteFolder, moveBoard, renameFolder } from './requests';
import type { BoardFolder, BoardRecord } from './types';

/*
 * The writes of the folders (BD7b C6). Each user action makes one `Idempotency-Key` and puts it in
 * the mutation's variables, so a retry reuses it. Every send goes through the SDK's write guard.
 * A folder or a board that moved on the server is refreshed from it: the folders and the lists
 * are invalidated after every write, success or refusal.
 */

/** The folders, the lists and the boards: a write may have changed any of them. */
const refresh = (): void => {
  invalidateBoardData();
};

/** What the name field says about a refused create or rename, in the mockup's words. */
export function folderNameError(error: unknown): string {
  const problem = (error as { problem?: { errors?: { pointer?: string; code?: string }[] } } | null)
    ?.problem;
  const field = problem?.errors?.find((e) => e.pointer === '/name');
  if (field?.code === 'duplicate') return 'A folder with this name already exists.';
  if (field !== undefined) return 'Use 1 to 80 characters.';
  const status = (error as { status?: number } | null)?.status;
  if (status === 412) return 'This folder was changed by someone else. Try again.';
  return errorDetail(error, 'Could not save the folder. Try again.');
}

/** Creates a folder; `onDone` gets it (the bar then shows its boards). */
export function useCreateFolder(onDone: (folder: BoardFolder) => void) {
  return useMutation<BoardFolder, Error, { name: string; idempotencyKey: string }>({
    mutationFn: guardedMutationFn((vars: { name: string; idempotencyKey: string }) =>
      createFolder(vars.name, vars.idempotencyKey),
    ),
    onSuccess: (folder) => {
      refresh();
      notify({ title: `Folder ${folder.name} created` });
      onDone(folder);
    },
  });
}

/** Renames a folder, sending the version it was read at. */
export function useRenameFolder(onDone: () => void) {
  return useMutation<
    BoardFolder,
    Error,
    { folder: Pick<BoardFolder, 'id' | 'version'>; name: string; idempotencyKey: string }
  >({
    mutationFn: guardedMutationFn(
      (vars: {
        folder: Pick<BoardFolder, 'id' | 'version'>;
        name: string;
        idempotencyKey: string;
      }) => renameFolder(vars.folder, vars.name, vars.idempotencyKey),
    ),
    onSuccess: (folder) => {
      refresh();
      notify({ title: `Folder renamed to ${folder.name}` });
      onDone();
    },
    onError: refresh,
  });
}

/** Deletes a folder: its boards are now in No folder. */
export function useDeleteFolder(onDone: (folder: BoardFolder) => void) {
  return useMutation<unknown, Error, { folder: BoardFolder; idempotencyKey: string }>({
    mutationFn: guardedMutationFn((vars: { folder: BoardFolder; idempotencyKey: string }) =>
      deleteFolder(vars.folder, vars.idempotencyKey),
    ),
    onSuccess: (_none, vars) => {
      refresh();
      notify({ title: folderDeletedText(vars.folder.name, vars.folder.board_count) });
      onDone(vars.folder);
    },
    onError: (error) => {
      refresh();
      notify({
        title: 'Could not delete the folder',
        description: errorDetail(error, 'Try again.'),
      });
    },
  });
}

/** Files a board in a folder, or takes it out with `null`. */
export function useMoveBoard() {
  const mutation = useMutation<
    BoardRecord,
    Error,
    {
      board: Pick<BoardRecord, 'key' | 'version' | 'title'>;
      folder: Pick<BoardFolder, 'id' | 'name'> | null;
      idempotencyKey: string;
    }
  >({
    mutationFn: guardedMutationFn(
      (vars: {
        board: Pick<BoardRecord, 'key' | 'version' | 'title'>;
        folder: Pick<BoardFolder, 'id' | 'name'> | null;
        idempotencyKey: string;
      }) => moveBoard(vars.board, vars.folder?.id ?? null, vars.idempotencyKey),
    ),
    onSuccess: (_board, vars) => {
      refresh();
      notify({
        title:
          vars.folder === null
            ? `${vars.board.title} is now in No folder`
            : `${vars.board.title} moved to ${vars.folder.name}`,
      });
    },
    onError: (error) => {
      refresh();
      notify({ title: 'Could not move the board', description: errorDetail(error, 'Try again.') });
    },
  });
  return {
    pending: mutation.isPending,
    /** Moves the board; `folder` is where it goes, `null` for No folder. */
    move: (
      board: Pick<BoardRecord, 'key' | 'version' | 'title'>,
      folder: Pick<BoardFolder, 'id' | 'name'> | null,
      onDone?: () => void,
    ) => {
      mutation.mutate(
        { board, folder, idempotencyKey: newIdempotencyKey() },
        onDone === undefined ? {} : { onSuccess: onDone },
      );
    },
  };
}
