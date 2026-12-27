import { entityQueryOptions, moduleRequest } from '@/shell/sdk';
import type { MeetingEntity } from './types';

/*
 * The one query the manifest names (`refs[].entityQuery`). The manifest is in the entry chunk and
 * may import only `./api`, so this file stays small: every list, mutation and schema of the module
 * is in `requests.ts`, which only the route chunks load.
 */

/** `['meetings', 'entity', 'M-n']`: `GET /api/v1/meetings/{key}`; its `ETag` is the version. */
export const meetingQuery = (ref: string) =>
  entityQueryOptions<'meetings', MeetingEntity>({
    module: 'meetings',
    ref,
    fetch: (signal) =>
      moduleRequest<MeetingEntity>('GET', '/api/v1/meetings/{key}', {
        pathParams: { key: ref },
        signal,
      }),
  });
