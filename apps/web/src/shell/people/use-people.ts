import { useMemo, useSyncExternalStore } from 'react';
import { useQueries } from '@tanstack/react-query';
import { useRouter } from '@tanstack/react-router';
import { getDataLayer } from '@/data/current';
import { normaliseHandle, type Person, type PersonKey } from './api';
import { createPeopleDirectory, type PeopleDirectory } from './directory';
import { isPeopleKey } from './purge';
import { personByHandleQuery, personQuery } from './queries';

export const SYSTEM_USER_ID = '00000000-0000-7000-8000-000000000001';
/**
 * Router context avoids importing `@/shell/services`, which imports the registry and SDK that
 * lazily load comments and people. Keep this module free of that dependency cycle (ID2 D10).
 */
export function usePersonRecord(key: PersonKey) {
  const { api, user } = useRouter().options.context.shell;
  const self =
    'id' in key ? key.id === user.id : normaliseHandle(key.handle) === normaliseHandle(user.handle);
  const system = 'id' in key && key.id === SYSTEM_USER_ID;
  const known: Person | undefined = self
    ? { id: user.id, handle: user.handle, display_name: user.name, avatar_url: null, active: true }
    : system
      ? {
          id: SYSTEM_USER_ID,
          handle: '@system',
          display_name: 'Wrapt',
          avatar_url: null,
          active: true,
        }
      : undefined;
  const options = 'id' in key ? personQuery(api, key.id) : personByHandleQuery(api, key.handle);
  const queries: (typeof options)[] =
    known || !('id' in key ? key.id : key.handle) ? [] : [options];
  const query = useQueries({ queries })[0];
  return {
    person: known ?? (query?.isError ? undefined : query?.data),
    isLoading: !known && query?.isPending === true,
    isError: !known && query?.isError === true,
  };
}
export function usePerson(id: string | null | undefined) {
  return usePersonRecord({ id: id ?? '' });
}

/** The legacy facade schedules missing names through the loader and observes its query cache. */
export function usePeople(): PeopleDirectory {
  const { api, user } = useRouter().options.context.shell;
  const { queryClient } = getDataLayer();
  const store = useMemo(() => {
    let revision = 0;
    return {
      subscribe: (listener: () => void) =>
        queryClient.getQueryCache().subscribe((event) => {
          if (!isPeopleKey(event.query.queryKey)) return;
          revision++;
          listener();
        }),
      snapshot: () => revision,
    };
  }, [queryClient]);
  useSyncExternalStore(store.subscribe, store.snapshot);
  return useMemo(() => createPeopleDirectory(user, api, queryClient), [user, api, queryClient]);
}
