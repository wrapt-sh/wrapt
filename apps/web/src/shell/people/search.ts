import { QueryObserver } from '@tanstack/react-query';
import { getDataLayer } from '@/data/current';
import { moduleRequest } from '@/data/module-api';
import type { PeopleApi, Person } from './api';
import { peopleSearchQuery } from './queries';

const api: PeopleApi = { request: moduleRequest };
const aborted = () => new DOMException('The people search was cancelled', 'AbortError');

/** One search observer per caller: aborting detaches it, and the last observer cancels the GET. */
export function findPeople(
  api: PeopleApi,
  q: string,
  signal: AbortSignal,
  limit: number,
): Promise<Person[]> {
  if (signal.aborted) return Promise.reject(aborted());
  const observer = new QueryObserver(
    getDataLayer().queryClient,
    peopleSearchQuery(api, { q, limit }),
  );
  return new Promise((resolve, reject) => {
    let unsubscribe: () => void = () => undefined;
    const dispose = () => {
      signal.removeEventListener('abort', onAbort);
      unsubscribe();
      observer.destroy();
    };
    const onAbort = () => {
      dispose();
      reject(aborted());
    };
    const settle = () => {
      const result = observer.getCurrentResult();
      if (result.isFetching || result.isPending) return;
      dispose();
      if (result.isError) reject(result.error);
      else resolve(result.data.items.filter((person) => person.active).slice(0, limit));
    };
    signal.addEventListener('abort', onAbort, { once: true });
    unsubscribe = observer.subscribe(settle);
    settle();
  });
}

/** Adapter for `@wrapt/editor`'s `services.searchPeople`, over the shared directory cache. */
export async function searchPeople(
  q: string,
  signal: AbortSignal,
): Promise<{ user_id: string; handle: string; name: string }[]> {
  const people = await findPeople(api, q, signal, 8);
  return people.map((person) => ({
    user_id: person.id,
    handle: person.handle,
    name: person.display_name,
  }));
}
