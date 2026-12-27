import type { BoardItem, CardFaceResolver } from '@wrapt/board-engine';
import type { QueryClient } from '@tanstack/react-query';
import { entityQuery, useEntity } from '@/shell/sdk';
import { cardDisplay, cardRef, type ResolvedEntity } from './card-display';

/** The title of an entity payload (every module's entity has a `title`; a few have a `name`). */
export function entityTitle(data: unknown): string | undefined {
  if (typeof data !== 'object' || data === null) return undefined;
  const record = data as Record<string, unknown>;
  const title = record['title'] ?? record['name'];
  return typeof title === 'string' ? title : undefined;
}

/**
 * What the entity query of `ref` says now, read from the cache without fetching. An error wins
 * over cached data: after a revocation the refetch fails and the earlier payload is still there,
 * and it must not be shown.
 */
export function resolvedFromCache(queryClient: QueryClient, ref: string): ResolvedEntity {
  const options = entityQuery(ref);
  if (options === undefined) return { state: 'unavailable' };
  if (options.queryKey === undefined) return { state: 'unavailable' };
  const state = queryClient.getQueryState(options.queryKey);
  if (state === undefined) return { state: 'loading' };
  if (state.status === 'error') return { state: 'unavailable' };
  if (state.status === 'success') return { state: 'ready', title: entityTitle(state.data) };
  return { state: 'loading' };
}

/** The face of a card as find and the export read it: from the query cache, permission-aware. */
export function cacheCardFace(queryClient: QueryClient): CardFaceResolver {
  return (item: BoardItem) => {
    const { available, title } = cardDisplay(item, resolvedFromCache(queryClient, cardRef(item)));
    return { available, title };
  };
}

/** The entity of a card for the DOM view: live, so it updates when the query is invalidated. */
export function useCardEntity(ref: string): { resolved: ResolvedEntity; data: unknown } {
  const query = useEntity(ref);
  if (query.isError) return { resolved: { state: 'unavailable' }, data: undefined };
  if (query.data !== undefined) {
    return { resolved: { state: 'ready', title: entityTitle(query.data) }, data: query.data };
  }
  // A query that is not running (an unknown or gated prefix) never resolves.
  if (query.fetchStatus === 'idle') {
    return { resolved: { state: 'unavailable' }, data: undefined };
  }
  return { resolved: { state: 'loading' }, data: undefined };
}
