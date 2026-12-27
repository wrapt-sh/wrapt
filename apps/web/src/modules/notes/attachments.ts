import { newIdempotencyKey } from '@wrapt/api-client/query';
import { useMutation } from '@tanstack/react-query';
import { guardedMutationFn, notify } from '@/shell/sdk';
import { invalidateNotes } from './invalidation';
import { attachNote, detachNote } from './requests';
import { errorDetail } from './errors';
import type { Note } from './types';

/**
 * Attach a page to a ref and detach it (NTS-FR-70). Both refetch the page and every links list
 * (`Backlinks` of this page and of the ref only); a refusal shows the server's detail. One
 * `Idempotency-Key` per user action.
 */
export function useAttachments(noteKey: string) {
  const mutation = useMutation<
    Note,
    Error,
    { op: 'attach' | 'detach'; target: string; idempotencyKey: string }
  >({
    mutationFn: guardedMutationFn(
      (vars: { op: 'attach' | 'detach'; target: string; idempotencyKey: string }) =>
        (vars.op === 'attach' ? attachNote : detachNote)(noteKey, vars.target, vars.idempotencyKey),
    ),
    onSuccess: (_note, vars) => {
      void invalidateNotes([noteKey, vars.target]);
    },
    onError: (error, vars) => {
      notify({
        title: vars.op === 'attach' ? 'Could not attach' : 'Could not detach',
        description: errorDetail(error, 'Try again.'),
      });
    },
  });
  return {
    attach: (target: string) => {
      mutation.mutate({ op: 'attach', target, idempotencyKey: newIdempotencyKey() });
    },
    detach: (target: string) => {
      mutation.mutate({ op: 'detach', target, idempotencyKey: newIdempotencyKey() });
    },
    pending: mutation.isPending,
  };
}
