import { parseQueryKey } from '@wrapt/api-client/query';
import { invalidateQueries } from '@/shell/sdk';

/*
 * Precise invalidation for Meetings (ADR-0021 §5a). A write or a live event refreshes the key
 * families it can change, named here, so the search, the Company picker, the recorder status and
 * the media are not read again after every edit. Always through the SDK `invalidateQueries`.
 */

interface Keyed {
  queryKey: readonly unknown[];
}

/** Any Meetings query; for reading the cache (not for invalidating it). */
export const isMeetingsQuery = (q: Keyed): boolean => q.queryKey[0] === 'meetings';

/** The `key` of an aux query whose params are `{key, ...}`. */
const paramsKey = (params: unknown): unknown =>
  typeof params === 'object' && params !== null && 'key' in params ? params.key : undefined;

const inList = (q: Keyed, ...collections: string[]): boolean => {
  const key = parseQueryKey(q.queryKey);
  return key?.module === 'meetings' && key.kind === 'list' && collections.includes(key.collection);
};

const isAux = (q: Keyed, names: readonly string[]): boolean => {
  const key = parseQueryKey(q.queryKey);
  return key?.module === 'meetings' && key.kind === 'aux' && names.includes(key.name);
};

const isEntity = (q: Keyed, ref?: string): boolean => {
  const key = parseQueryKey(q.queryKey);
  return (
    key?.module === 'meetings' && key.kind === 'entity' && (ref === undefined || key.ref === ref)
  );
};

const isAuxOf = (q: Keyed, names: readonly string[], ref: string): boolean => {
  const key = parseQueryKey(q.queryKey);
  return (
    key?.module === 'meetings' &&
    key.kind === 'aux' &&
    names.includes(key.name) &&
    paramsKey(key.params) === ref
  );
};

const SERIES = ['series-list', 'series'] as const;

/**
 * After a write on meeting `ref` (success or conflict): the meeting, the meetings and action item
 * lists, that meeting's `links` and `transcript`, and the `search` and `companies` reads, because
 * a delete, a rename (speaker, summary), a company link or a visibility change decides what they
 * show. A delete or a visibility change (also sharing) refreshes the series too; other edits do
 * not. Not recorder or media.
 */
export function invalidateMeetingWrite(
  ref: string,
  { visibility }: { visibility: boolean } = { visibility: false },
): Promise<void> {
  return invalidateQueries({
    predicate: (q) =>
      inList(q, 'meetings', 'action_items') ||
      isEntity(q, ref) ||
      isAuxOf(q, ['links', 'transcript'], ref) ||
      isAux(q, ['search', 'companies']) ||
      (visibility && isAux(q, SERIES)),
  });
}

/** After a series setting changes: the series, the series list and the meetings list. */
export function invalidateMeetingSeries(): Promise<void> {
  return invalidateQueries({
    predicate: (q) => isAux(q, SERIES) || inList(q, 'meetings'),
  });
}

/**
 * After Tasks decides a suggestion that Meetings shows as waiting: the action item lists, the
 * meetings list and the meeting entities (their suggestion state).
 */
export function invalidateMeetingActionItems(): Promise<void> {
  return invalidateQueries({
    predicate: (q) => inList(q, 'action_items', 'meetings') || isEntity(q),
  });
}
