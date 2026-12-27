import { hashKey, useQueryClient, type Query } from '@tanstack/react-query';
import { useEffect, useState } from 'react';
import { entityQuery, invalidateQueries, useEntity } from '@/shell/sdk';

/*
 * The Agent edits tab reads three kinds of derived note state that the realtime bridge maps to no
 * topic and that its revocation path does not select: the page's pending proposals, the proposals'
 * details and the page's recorded agent edits. The Share dialog reads a fourth, the page's shares.
 * They are view-scoped dependents of the note's entity query (WK2b D17):
 *
 * - the panel renders and enables them only while the entity holds real data (not a tree row
 *   used as a placeholder) that a fetch has settled, so they start after the entity's first
 *   successful read;
 * - they use `gcTime: 0`, are never persisted (no manifest `persist` entry) and are cancelled when
 *   the panel unmounts;
 * - whenever the entity query completes a successful fetch they are invalidated. SV8b's
 *   `review.proposal.*` events about a note have the note as subject, and `notes.note.edited` and
 *   `notes.edit.reverted` are on `entity:N-n`, so each makes the bridge refetch the entity; so do a
 *   reconnect and a `resync`.
 *
 * A scoped `resync {acl_changed}` or an `error forbidden` quarantines the entity: the data layer
 * resets the observed query, `real` turns false, the panel unmounts and its queries, cancelled and
 * unobserved with `gcTime: 0`, leave the cache. A late response finds no query, and the data layer
 * drops a read whose authorization generation advanced while it was out.
 */

/** The options every dependent query adds: nothing outlives the view. */
export const DEPENDENT_OPTIONS = { gcTime: 0 } as const;

/** Whether `query` is one of the dependents of the page `ref`. */
export function isNoteDependent(ref: string) {
  return (query: Query): boolean => {
    const key = query.queryKey;
    if (key[0] === 'notes' && key[1] === 'aux' && (key[2] === 'edits' || key[2] === 'shares'))
      return key[3] === ref;
    if (key[0] === 'shell' && key[1] === 'list' && key[2] === 'proposals')
      return (key[3] as { target?: unknown } | undefined)?.target === ref;
    if (key[0] === 'shell' && key[1] === 'aux' && key[2] === 'proposal') {
      // A detail names its target once loaded; before that it belongs to this panel's row.
      const target = (query.state.data as { target_ref?: string | null } | undefined)?.target_ref;
      return target === undefined || target === ref;
    }
    return false;
  };
}

/** Refreshes the page's dependents and the page itself (after a decision or a revert). */
export function refreshNote(ref: string): void {
  // Through the SDK's read epochs, so a read already in flight is sent again.
  void invalidateQueries({ predicate: isNoteDependent(ref) });
  const queryKey = entityQuery(ref)?.queryKey;
  if (queryKey) void invalidateQueries({ queryKey, exact: true });
}

/**
 * Whether the panel's queries may exist: true while `useEntity(ref)` holds real data from a
 * settled fetch. Also keeps them fresh: every successful entity fetch invalidates them.
 */
export function useNoteDependents(ref: string): boolean {
  const queryClient = useQueryClient();
  const entity = useEntity(ref);
  const real = entity.data !== undefined && !entity.isPlaceholderData;
  // A latch: it opens when real data is at rest and closes only when the data is gone, so a
  // background refetch of the entity does not unmount the panel.
  const [open, setOpen] = useState(false);
  if (real && !entity.isFetching && !open) setOpen(true);
  if (!real && open) setOpen(false);

  useEffect(() => {
    const queryKey = entityQuery(ref)?.queryKey;
    if (!queryKey) return undefined;
    const hash = hashKey(queryKey);
    return queryClient.getQueryCache().subscribe((event) => {
      if (
        event.type === 'updated' &&
        event.action.type === 'success' &&
        event.query.queryHash === hash
      ) {
        void invalidateQueries({ predicate: isNoteDependent(ref) });
      }
    });
  }, [queryClient, ref]);

  useEffect(
    () => () => {
      void queryClient.cancelQueries({ predicate: isNoteDependent(ref) });
    },
    [queryClient, ref],
  );

  return open && real;
}
