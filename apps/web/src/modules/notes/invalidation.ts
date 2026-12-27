import { parseQueryKey } from '@wrapt/api-client/query';
import { invalidateQueries } from '@/shell/sdk';

/*
 * Precise invalidation for the Notes module (ADR-0021 §5a). Every refresh goes through the SDK's
 * `invalidateQueries`, which moves the read epoch so a read already in flight is sent again. The
 * helper names the key families a Notes write can change (an allow-list), so a new aux key is not
 * refreshed by accident. The proposals and their details belong to `dependents.ts`, not here.
 */

/** Recents, whatever their project and length: a visit has been recorded, and visits have no topic. */
export function invalidateOpened(): Promise<void> {
  return invalidateQueries({
    predicate: (query) => {
      const key = parseQueryKey(query.queryKey);
      if (key?.module !== 'notes' || key.kind !== 'list') return false;
      return (key.params as { view?: unknown } | undefined)?.view === 'opened';
    },
  });
}

/**
 * The Notes lists (collection `notes`: spaces, tree, shared, recent, opened, trash), the entities of
 * `refs` (all when omitted), their recorded agent edits and their shares (`['notes', 'aux', 'edits',
 * ref]`, `['notes', 'aux', 'shares', ref]`). With `refs`,
 * also the shell's links of those endpoints (`['shell', 'aux', 'links', ref]`, the backlinks of a
 * page and of the ref it was attached to or detached from): an attach changes both ends.
 */
export function invalidateNotes(refs?: readonly string[]): Promise<void> {
  const affected = refs === undefined ? undefined : new Set(refs);
  const reaches = (ref: unknown): boolean =>
    affected === undefined || (typeof ref === 'string' && affected.has(ref));
  return invalidateQueries({
    predicate: (query) => {
      const key = parseQueryKey(query.queryKey);
      if (key === undefined) return false;
      if (key.module === 'notes') {
        if (key.kind === 'list') return key.collection === 'notes';
        if (key.kind === 'entity') return reaches(key.ref);
        return (key.name === 'edits' || key.name === 'shares') && reaches(key.params);
      }
      return (
        affected !== undefined &&
        key.module === 'shell' &&
        key.kind === 'aux' &&
        key.name === 'links' &&
        reaches(key.params)
      );
    },
  });
}
