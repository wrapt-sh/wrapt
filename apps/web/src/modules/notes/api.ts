import { entityQueryOptions, moduleRequest } from '@/shell/sdk';
import type { Note } from './types';

/*
 * The one query the manifest names (`refs[].entityQuery`). The manifest is in the entry chunk and
 * may import only `./api`, so this file stays small: every list, mutation and schema of the module
 * is in `requests.ts`, which only the route chunks load (WK2b D14).
 */

/** `['notes', 'entity', ref]`: `GET /api/v1/notes/{key}`. */
export const noteQuery = (ref: string) =>
  entityQueryOptions<'notes', Note>({
    module: 'notes',
    ref,
    fetch: (signal) =>
      moduleRequest<Note>('GET', '/api/v1/notes/{key}', { pathParams: { key: ref }, signal }),
  });
