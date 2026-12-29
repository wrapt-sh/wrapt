import type { Paths } from '@wrapt/api-client/client';
import { newIdempotencyKey, parseQueryKey, unwrap } from '@wrapt/api-client/query';
import { useMutation } from '@tanstack/react-query';
import { entityQueryOptions, invalidateQueries } from '@/data/bound-queries';
import { moduleRequest } from '@/data/module-api';
import { guardedMutationFn } from '@/data/write-guard';

type Json200<T> = T extends { responses: { 200: { content: { 'application/json': infer R } } } }
  ? R
  : never;

type Body<T> = T extends { requestBody: { content: { 'application/json': infer B } } } ? B : never;

/** `GET /api/v1/directory/{ref}`: the record as the Directory sees it, with its merges. */
export type DirectoryPeek = Json200<Paths['/api/v1/directory/{ref}']['get']>;
export type DirectoryMerge = DirectoryPeek['merges'][number];
export type MergeBody = Body<Paths['/api/v1/directory/{ref}:merge']['post']>;
export type MergeDone = Json200<Paths['/api/v1/directory/{ref}:merge']['post']>;
export type UnmergeDone = Json200<Paths['/api/v1/directory/{ref}:unmerge']['post']>;

/**
 * The Directory's read of `P-n` or `C-n`: the panel shows all of it, the CRM only its merges. Its
 * key is an entity key, so a live change of the contact reads it again (`entity:<ref>`). The
 * record is put together from many rows and has no version of its own, so the write ledger, which
 * holds the CRM's person or company under the same ref, leaves it alone.
 */
export const directoryPeekQuery = (ref: string) =>
  entityQueryOptions<'shell', DirectoryPeek>({
    module: 'shell',
    ref,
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

/** Reads both contacts of a merge or an undo again, whoever shows them. */
const refreshContacts = (refs: readonly string[]): Promise<void> =>
  invalidateQueries({
    predicate: (query) => {
      const key = parseQueryKey(query.queryKey);
      return key?.kind === 'entity' && refs.includes(key.ref);
    },
  });

/**
 * Undo a merge into `ref`. Whatever the answer, both contacts are read again, so a refusal shows
 * fresh data too; `onChanged` refreshes what else the caller shows of them.
 */
export function useUndoMerge(
  ref: string,
  fromRef: string,
  onChanged?: (refs: readonly string[]) => Promise<void>,
) {
  return useMutation({
    mutationFn: ({ mergeId, key }: { mergeId: string; key: string }) =>
      unmergeDirectory(ref, mergeId, key),
    onSettled: async () => {
      await Promise.all([refreshContacts([ref, fromRef]), onChanged?.([ref, fromRef])]);
    },
  });
}

/** `POST /api/v1/directory/{ref}:merge`: `body.from` goes into `ref` (admin only). */
async function mergeDirectory(ref: string, body: MergeBody, key: string): Promise<MergeDone> {
  return unwrap(
    await guardedMutationFn(() =>
      moduleRequest<MergeDone>('POST', '/api/v1/directory/{ref}:merge', {
        pathParams: { ref },
        body,
        idempotencyKey: key,
      }),
    )(undefined),
  );
}

/**
 * Merge two contacts. `onMerged` runs before they are read again, so the caller can leave the one
 * that went; as with an undo, both are read again whatever the answer.
 */
export function useMergeContacts(onMerged: (done: MergeDone) => void) {
  return useMutation({
    mutationFn: ({ into, body, key }: { into: string; body: MergeBody; key: string }) =>
      mergeDirectory(into, body, key),
    onSuccess: onMerged,
    onSettled: (_done, _error, { into, body }) => refreshContacts([into, body.from]),
  });
}
