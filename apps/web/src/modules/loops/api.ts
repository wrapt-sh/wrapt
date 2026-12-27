import { parseRef } from '@wrapt/api-client/refs';
import { entityQueryOptions, moduleRequest } from '@/shell/sdk';
import type { LoopDetail, LoopEntity, RunDetail, RunEntity } from './types';

/*
 * The one query the manifest names (`refs[].entityQuery`). The manifest is in the entry chunk and
 * may import only `./api`, so this file stays small: every list, mutation and schema of the module
 * is in `requests.ts`, which only the route chunks load.
 */

/** The loop with `ref` and `version` at the top and the detail beside (D4). */
export const toLoopEntity = (detail: LoopDetail): LoopEntity => ({ ...detail.loop, detail });

/** A run as an entity: the API has no run version, so it is 0 and every change frame refetches. */
export const toRunEntity = ({ run, outputs }: RunDetail): RunEntity => ({
  ref: run.ref,
  id: run.id,
  version: 0,
  updated_at: run.finished_at ?? run.started_at ?? run.queued_at,
  run,
  outputs,
});

/** `['loops', 'entity', 'L-n']`: the loop with its detail (the screens' typed entry). */
export const loopEntityQuery = (ref: string) =>
  entityQueryOptions<'loops', LoopEntity>({
    module: 'loops',
    ref,
    fetch: async (signal) => {
      const r = await moduleRequest<LoopDetail>('GET', '/api/v1/loops/{key}', {
        pathParams: { key: ref },
        signal,
      });
      return { ...r, data: r.data === undefined ? undefined : toLoopEntity(r.data) };
    },
  });

/** `['loops', 'entity', 'L-n/run-m']`: a run with its outputs. */
export const runEntityQuery = (ref: string, key: string, number: number) =>
  entityQueryOptions<'loops', RunEntity>({
    module: 'loops',
    ref,
    fetch: async (signal) => {
      const r = await moduleRequest<RunDetail>('GET', '/api/v1/loops/{key}/runs/{n}', {
        pathParams: { key, n: String(number) },
        signal,
      });
      return { ...r, data: r.data === undefined ? undefined : toRunEntity(r.data) };
    },
  });

/**
 * `['loops', 'entity', ref]`: `GET /api/v1/loops/{key}` for `L-n`, and `GET .../runs/{n}` for
 * `L-n/run-m` (hover cards and peeks of a run ref ask the same function).
 */
export const loopQuery = (ref: string) => {
  const parsed = parseRef(ref);
  const child = parsed.ok && parsed.value.type === 'key' ? parsed.value.child : undefined;
  if (child?.kind === 'run') {
    return runEntityQuery(ref, ref.slice(0, ref.indexOf('/')), child.number);
  }
  return loopEntityQuery(ref);
};
