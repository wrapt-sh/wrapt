import { auxKey } from '@wrapt/api-client/query';
import { getDataLayer } from '@/data/current';
import type { QueryClient } from '@tanstack/react-query';
import type { CurrentUser } from '@/shell/user';
import type { PeopleApi, Person } from './api';
import { personQuery } from './queries';

export interface PeopleDirectory {
  lookup(id: string): { name: string; handle: string } | undefined;
  displayName(id: string | null | undefined, actorKind?: string): string;
}
/** Legacy synchronous callers share the directory cache; rendering actors uses `PersonName`. */
export function createPeopleDirectory(
  user: CurrentUser,
  api?: PeopleApi,
  queryClient?: QueryClient,
): PeopleDirectory {
  const cached = (id: string) => {
    let client = queryClient;
    if (!client) {
      try {
        client = getDataLayer().queryClient;
      } catch {
        return undefined;
      }
    }
    const key = api ? personQuery(api, id).queryKey : auxKey('shell', 'person', { id });
    const state = client.getQueryState<Person | null>(key);
    if (!state && api) {
      // Synchronous callers include render functions. Start the batched read after rendering,
      // rechecking the cache so several callers for the same id share one query.
      const target = client;
      queueMicrotask(() => {
        if (!target.getQueryState(key))
          void target.query(personQuery(api, id)).catch(() => undefined);
      });
    }
    return state;
  };
  return {
    lookup: (id) => {
      if (id === user.id) return { name: user.name, handle: user.handle };
      const state = cached(id);
      return state?.status === 'success' && state.data
        ? { name: state.data.display_name, handle: state.data.handle }
        : undefined;
    },
    displayName: (id, actorKind) => {
      const known = id === user.id || id === '00000000-0000-7000-8000-000000000001';
      const state = id && !known ? cached(id) : undefined;
      const name =
        id === '00000000-0000-7000-8000-000000000001'
          ? 'Wrapt'
          : id === user.id
            ? user.name
            : state?.status === 'error'
              ? 'Name unavailable'
              : state?.data
                ? state.data.display_name
                : id && (state?.status === 'pending' || (!state && api))
                  ? 'Loading name'
                  : 'Unknown person';
      return actorKind === 'agent' ? `Agent for ${name}` : name;
    },
  };
}
