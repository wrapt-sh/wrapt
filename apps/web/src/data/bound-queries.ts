/**
 * The factories a module or the shell calls: `createQueryFactories` bound to the app's data layer
 * (`current.ts`). The layer is read when a query runs, not when options are built, so manifests
 * may call them at import time (the registry validates `entityQuery` keys before boot).
 */
import { getDataLayer } from './current';
import type { InvalidateQueryFilters } from '@tanstack/react-query';
import { createQueryFactories } from './queries';

const bound = createQueryFactories(() => getDataLayer().readContext);

/** `entityQueryOptions({ module, ref, fetch })`: the entity as a query. */
export const entityQueryOptions = bound.entityQueryOptions;
/** `listQueryOptions({ module, collection, params, fetch, partialRows? })`. */
export const listQueryOptions = bound.listQueryOptions;
/** `infiniteListQueryOptions({ module, collection, params, fetch, initialPageParam, getNextPageParam })`. */
export const infiniteListQueryOptions = bound.infiniteListQueryOptions;
/** `auxQueryOptions({ module, name, params, fetch })`. */
export const auxQueryOptions = bound.auxQueryOptions;

/** Invalidates through read epochs, including reads already in flight. */
export const invalidateQueries = (filters: InvalidateQueryFilters): Promise<void> =>
  getDataLayer().readEpochs.invalidate(filters);
