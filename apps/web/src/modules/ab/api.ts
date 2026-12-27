import { entityQueryOptions, moduleRequest } from '@/shell/sdk';
import type { Experiment, Flag } from './types';

/*
 * The one query the manifest names (`refs[].entityQuery`). The manifest is in the entry chunk and
 * may import only `./api`, so this file stays small: the lists, results and writes are in
 * `requests.ts`, which only the route chunks load.
 */

/** `['ab', 'entity', 'AB-n']`: `GET /api/v1/ab/{key}`. */
export const experimentQuery = (ref: string) =>
  entityQueryOptions<'ab', Experiment>({
    module: 'ab',
    ref,
    fetch: (signal) =>
      moduleRequest<Experiment>('GET', '/api/v1/ab/{key}', { pathParams: { key: ref }, signal }),
  });

/** `['ab', 'entity', 'FF-n']`: `GET /api/v1/ab/flags/{key}`. */
export const flagQuery = (ref: string) =>
  entityQueryOptions<'ab', Flag>({
    module: 'ab',
    ref,
    fetch: (signal) =>
      moduleRequest<Flag>('GET', '/api/v1/ab/flags/{key}', { pathParams: { key: ref }, signal }),
  });
