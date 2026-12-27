import { entityQueryOptions, moduleRequest } from '@/shell/sdk';
import type { BoardRecord } from './types';
// Registers the offline database's sign-out cleanup from the first page load (BD7b C4); the
// manifest imports this file, so the cleanup is in the entry chunk without a manifest import.
import './offline-db';

/*
 * The one query the manifest names (`refs[].entityQuery`). The manifest is in the entry chunk and
 * may import only `./api`, so this file stays small: every list, mutation and shape of the module
 * is in `requests.ts`, which only the route chunks load (as in Notes).
 */

/** `['boards', 'entity', ref]`: `GET /api/v1/boards/{key}`. */
export const boardQuery = (ref: string) =>
  entityQueryOptions<'boards', BoardRecord>({
    module: 'boards',
    ref,
    fetch: (signal) =>
      moduleRequest<BoardRecord>('GET', '/api/v1/boards/{key}', {
        pathParams: { key: ref },
        signal,
      }),
  });
