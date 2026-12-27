import type { QueryKey } from '@tanstack/react-query';
import { getDataLayer } from '@/data/current';
import type { DataLayer } from '@/data/layer';
import { registerClearHook } from '@/data/session';
import type { PeopleApi } from './api';
import { getPeopleLoader, type PeopleLoader } from './loader';

export function isPeopleKey(key: unknown): key is QueryKey {
  return (
    Array.isArray(key) &&
    key[0] === 'shell' &&
    key[1] === 'aux' &&
    ['person', 'person-handle', 'people'].includes(String(key[2]))
  );
}
const bindings = new WeakMap<DataLayer, Set<PeopleLoader>>();

/** Access changes reset observed queries, so a mounted observer cannot keep an older name. */
export function purgePeople(layer: DataLayer, loaders: Iterable<PeopleLoader>): void {
  const predicate = (query: { queryKey: QueryKey }) => isPeopleKey(query.queryKey);
  void layer.queryClient.cancelQueries({ predicate });
  for (const loader of loaders) loader.invalidate();
  layer.queryClient.removeQueries({
    predicate: (query) => predicate(query) && query.getObserversCount() === 0,
  });
  void layer.queryClient.resetQueries({
    predicate: (query) => predicate(query) && query.getObserversCount() > 0,
  });
}

/** Lazily subscribe through the data layer, without making `src/data` import the shell. */
export function bindPeople(api: PeopleApi): void {
  const layer = getDataLayer();
  let loaders = bindings.get(layer);
  if (loaders) {
    loaders.add(getPeopleLoader(api));
    return;
  }
  loaders = new Set([getPeopleLoader(api)]);
  bindings.set(layer, loaders);
  const current = loaders;
  const offAccess = layer.onAccessChange(() => {
    purgePeople(layer, current);
  });
  const offClear = registerClearHook(() => {
    for (const loader of current) loader.clear();
    layer.queryClient.removeQueries({ predicate: (query) => isPeopleKey(query.queryKey) });
  });
  const offCache = layer.queryClient.getQueryCache().subscribe((event) => {
    if (
      event.type !== 'removed' ||
      layer.queryClient
        .getQueryCache()
        .getAll()
        .some((query) => isPeopleKey(query.queryKey))
    )
      return;
    for (const loader of current) loader.clear();
    offAccess();
    offClear();
    offCache();
    bindings.delete(layer);
  });
}
