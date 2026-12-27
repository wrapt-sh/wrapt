import type { Paths } from '@wrapt/api-client/client';
import { newIdempotencyKey, parseQueryKey, unwrap } from '@wrapt/api-client/query';
import { useMutation } from '@tanstack/react-query';
import { auxQueryOptions, guardedMutationFn, invalidateQueries, moduleRequest } from '@/shell/sdk';
import { invalidateCrm } from './api';

type Json200<T> = T extends { responses: { 200: { content: { 'application/json': infer R } } } }
  ? R
  : never;

/** `GET /api/v1/directory/{ref}`: the record as the Directory sees it, with its merges. */
export type DirectoryPeek = Json200<Paths['/api/v1/directory/{ref}']['get']>;
export type DirectoryMerge = DirectoryPeek['merges'][number];
export type UnmergeDone = Json200<Paths['/api/v1/directory/{ref}:unmerge']['post']>;

const PEEK = 'directory-peek';

/** The Directory's read of `P-n` or `C-n`; the CRM shows only its merges. */
export const directoryPeekQuery = (ref: string) =>
  auxQueryOptions<DirectoryPeek>({
    module: 'crm',
    name: PEEK,
    params: { ref },
    fetch: (signal) =>
      moduleRequest<DirectoryPeek>('GET', '/api/v1/directory/{ref}', {
        pathParams: { ref },
        signal,
      }),
  });

/** `POST /api/v1/directory/{ref}:unmerge`: undoes one merge into `ref` (admin only). */
export async function unmergeDirectory(
  ref: string,
  mergeId: string,
  key: string = newIdempotencyKey(),
): Promise<UnmergeDone> {
  return unwrap(
    await guardedMutationFn(() =>
      moduleRequest<UnmergeDone>('POST', '/api/v1/directory/{ref}:unmerge', {
        pathParams: { ref },
        body: { merge_id: mergeId },
        idempotencyKey: key,
      }),
    )(undefined),
  );
}

/**
 * Undo a merge into `ref`. Whatever the answer, the CRM reads of both records and the peek are
 * read again, so a refusal shows fresh data too.
 */
export function useUndoMerge(ref: string, fromRef: string) {
  return useMutation({
    mutationFn: ({ mergeId, key }: { mergeId: string; key: string }) =>
      unmergeDirectory(ref, mergeId, key),
    onSettled: async () => {
      await invalidateCrm([ref, fromRef]);
      await invalidateQueries({
        predicate: (query) => {
          const key = parseQueryKey(query.queryKey);
          return key?.kind === 'aux' && key.module === 'crm' && key.name === PEEK;
        },
      });
    },
  });
}
