/**
 * `entityQuery(ref)` and `useEntity(ref)` (plan 4.4): the manifest's `RefSpec.entityQuery`, found
 * by the ref's prefix through the registry the viewer sees.
 */
import { parseRef, refIdentity } from '@wrapt/api-client/refs';
import { entityKey, listKey, listRows, rowRef } from '@wrapt/api-client/query';
import { skipToken, useQuery, type UseQueryResult } from '@tanstack/react-query';
import { isModuleVisible } from '@/shell/gating';
import type { EntityPayload, EntityQueryOptions } from '@/shell/sdk/manifest';
import { getDataLayer } from './current';

interface Resolved {
  module: string;
  collection: string;
  canonical: string;
  options: EntityQueryOptions;
}

/** The ref spec, collection and options of a ref; `undefined` for an unknown or gated prefix. */
function resolve(ref: string): Resolved | undefined {
  const { registry, viewer } = getDataLayer();
  const parsed = parseRef(ref);
  if (!parsed.ok || parsed.value.type !== 'key') return undefined;
  const key = parsed.value;
  const spec = registry.refSpecFor(key.prefix);
  if (!spec) return undefined;
  const owner = registry.modules.find((m) => m.refs?.includes(spec));
  if (owner && !isModuleVisible(owner, viewer())) return undefined;
  const canonical = refIdentity(key);
  return {
    module: owner?.id ?? 'shell',
    collection: spec.collection,
    canonical,
    options: spec.entityQuery(canonical) as EntityQueryOptions,
  };
}

/** The entity query options of a ref (canonical ref in the key), or `undefined`. */
export function entityQuery(ref: string): EntityQueryOptions | undefined {
  return resolve(ref)?.options;
}

/**
 * The entity of a ref. A matching row of a cached list of the collection is the placeholder, so a
 * detail view opens instantly. An unknown or gated ref never fetches (`data` stays undefined).
 */
export function useEntity(ref: string): UseQueryResult<EntityPayload> {
  const resolved = resolve(ref);
  const { queryClient } = getDataLayer();
  // An unknown ref still needs a key; its query is disabled, so it never runs. The key names no
  // ref: the shell has views of its own under those, which this must neither show nor disable.
  const queryKey = resolved?.options.queryKey ?? entityKey('shell', '');
  return useQuery({
    ...(resolved?.options ?? { queryFn: skipToken }),
    queryKey,
    enabled: resolved !== undefined,
    placeholderData: () => {
      if (!resolved) return undefined;
      for (const [, data] of queryClient.getQueriesData({
        queryKey: listKey(resolved.module, resolved.collection),
      })) {
        const row = listRows(data).find((r) => rowRef(r) === resolved.canonical);
        if (row !== undefined) return row as EntityPayload;
      }
      return undefined;
    },
  });
}
