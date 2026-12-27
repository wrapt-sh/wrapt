import { newIdempotencyKey } from '@wrapt/api-client/query';
import {
  useMutation,
  useQueryClient,
  type InfiniteData,
  type QueryKey,
} from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { guardedMutationFn, notify, useWriteState } from '@/shell/sdk';
import { invalidateBoardData } from './invalidation';
import { errorDetail } from './errors';
import { createBoard, setStar } from './requests';
import type { BoardPage, BoardRecord, CreateBoard } from './types';

/*
 * The writes of the Boards list. Each user action makes one `Idempotency-Key` and puts it in the
 * mutation's variables, so a retry of the same action reuses it and a second action gets its own.
 * Every send goes through the SDK's write guard (offline and read-only maintenance refuse it with
 * the reason). Refusals without a form of their own become notices.
 */

/** The lists of the module: `['boards', 'list', ...]`. */
const isBoardList = (key: QueryKey): boolean => key[0] === 'boards' && key[1] === 'list';

function failedToCreate(error: unknown): void {
  notify({ title: 'Could not create the board', description: errorDetail(error, 'Try again.') });
}

interface StarVars {
  key: string;
  starred: boolean;
  idempotencyKey: string;
}

interface StarContext {
  previous: [QueryKey, InfiniteData<BoardPage> | undefined][];
}

export function useBoardActions() {
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const writeState = useWriteState();

  /** Create and star: the lists and the boards, not the templates or the shortcuts. */
  const refresh = (): void => {
    invalidateBoardData();
  };

  const create = useMutation<BoardRecord, Error, { body: CreateBoard; idempotencyKey: string }>({
    mutationFn: guardedMutationFn((vars: { body: CreateBoard; idempotencyKey: string }) =>
      createBoard(vars.body, vars.idempotencyKey),
    ),
    onSuccess: (board: BoardRecord) => {
      refresh();
      void navigate({ to: '/boards/$key', params: { key: board.key } });
    },
  });

  // The star shows at once on every cached list, and goes back if the server refuses.
  const star = useMutation<unknown, Error, StarVars, StarContext>({
    mutationFn: guardedMutationFn((vars: StarVars) =>
      setStar(vars.key, vars.starred, vars.idempotencyKey),
    ),
    onMutate: async (vars) => {
      await queryClient.cancelQueries({ predicate: (q) => isBoardList(q.queryKey) });
      const previous = queryClient.getQueriesData<InfiniteData<BoardPage>>({
        predicate: (q) => isBoardList(q.queryKey),
      });
      queryClient.setQueriesData<InfiniteData<BoardPage>>(
        { predicate: (q) => isBoardList(q.queryKey) },
        (data) =>
          data === undefined
            ? data
            : {
                ...data,
                pages: data.pages.map((page) => ({
                  ...page,
                  items: page.items.map((b) =>
                    b.key === vars.key ? { ...b, starred: vars.starred } : b,
                  ),
                })),
              },
      );
      return { previous };
    },
    onError: (error, vars, context) => {
      for (const [key, page] of context?.previous ?? []) queryClient.setQueryData(key, page);
      notify({
        title: vars.starred ? 'Could not star the board' : 'Could not unstar the board',
        description: errorDetail(error, 'Try again.'),
      });
    },
    onSettled: refresh,
  });

  return {
    writeState,
    /** Creates a board (blank without `template`) and opens it; `onError` gets the failure. */
    createBoard: (body: CreateBoard, onError?: (error: unknown) => void) => {
      create.mutate(
        { body, idempotencyKey: newIdempotencyKey() },
        { onError: onError ?? failedToCreate },
      );
    },
    createPending: create.isPending,
    /** Stars or unstars; the list shows it before the server answers. */
    toggleStar: (board: Pick<BoardRecord, 'key' | 'starred'>) => {
      star.mutate({
        key: board.key,
        starred: !board.starred,
        idempotencyKey: newIdempotencyKey(),
      });
    },
    refresh,
  };
}
