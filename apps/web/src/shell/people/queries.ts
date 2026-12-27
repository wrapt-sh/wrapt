import { auxQueryOptions } from '@/data/bound-queries';
import { normaliseHandle, searchPeople, type PeopleApi, type PeopleSearch } from './api';
import { getPeopleLoader } from './loader';
import { bindPeople } from './purge';

const freshness = { staleTime: 5 * 60_000, gcTime: 30 * 60_000, refetchInterval: 5 * 60_000 };
export function personQuery(api: PeopleApi, id: string) {
  return {
    ...auxQueryOptions({
      module: 'shell',
      name: 'person',
      params: { id },
      fetch: async (signal) => {
        bindPeople(api);
        return {
          data: await getPeopleLoader(api).load({ id }, signal),
          response: new Response(null),
        };
      },
    }),
    ...freshness,
  };
}
export function personByHandleQuery(api: PeopleApi, rawHandle: string) {
  const handle = normaliseHandle(rawHandle);
  return {
    ...auxQueryOptions({
      module: 'shell',
      name: 'person-handle',
      params: { handle },
      fetch: async (signal) => {
        bindPeople(api);
        return {
          data: await getPeopleLoader(api).load({ handle }, signal),
          response: new Response(null),
        };
      },
    }),
    ...freshness,
  };
}
export function peopleSearchQuery(api: PeopleApi, params: PeopleSearch) {
  return {
    ...auxQueryOptions({
      module: 'shell',
      name: 'people',
      params,
      fetch: (signal) => {
        bindPeople(api);
        return searchPeople(api, params, signal);
      },
    }),
    ...freshness,
  };
}
