import { lazy, Suspense } from 'react';
import { useQueries, useQuery } from '@tanstack/react-query';
import { useRouter } from '@tanstack/react-router';
import { auxQueryOptions } from '@/data/bound-queries';
import type { PeopleApi, Person } from './api';
import type { PersonNameProps } from './PersonName';
import type { PersonAvatarProps } from './PersonAvatar';
import { AvatarPlaceholder } from './AvatarPlaceholder';

export type { PersonAvatarProps } from './PersonAvatar';

// Manifests import the SDK eagerly. Keep its people surface independent of the directory's
// implementation imports, even when a lazy screen also uses those implementations (ID2 D19).
const Name = /* @__PURE__ */ lazy(() =>
  import('./PersonName').then((m) => ({ default: m.PersonName })),
);
const Chip = /* @__PURE__ */ lazy(() =>
  import('./PersonChip').then((m) => ({ default: m.PersonChip })),
);
const BoundAvatar = /* @__PURE__ */ lazy(() =>
  import('./PersonAvatar').then((m) => ({ default: m.PersonAvatar })),
);

/** The same box as the loading state of `PersonName`, so the line keeps its height. */
function LoadingName() {
  return (
    <span
      role="status"
      className="inline-block h-4 w-24 animate-pulse rounded-sm bg-sunken align-middle motion-reduce:animate-none"
    >
      <span className="sr-only">Loading name</span>
    </span>
  );
}
export function PersonName(props: PersonNameProps) {
  return (
    <Suspense fallback={<LoadingName />}>
      <Name {...props} />
    </Suspense>
  );
}
export function PersonChip(props: PersonNameProps) {
  return (
    <Suspense fallback={<LoadingName />}>
      <Chip {...props} />
    </Suspense>
  );
}

/** A task-card avatar with no footprint for an unassigned value; no caller boundary is needed. */
export function PersonAvatar(props: PersonAvatarProps) {
  if (props.userId == null && props.handle === undefined) return null;
  return (
    <Suspense fallback={<AvatarPlaceholder {...props} />}>
      <BoundAvatar {...props} />
    </Suspense>
  );
}

function knownPerson(
  user: { id: string; handle: string; name: string },
  id: string | null | undefined,
): Person | undefined {
  return id === user.id
    ? {
        id: user.id,
        handle: user.handle,
        display_name: user.name,
        avatar_url: null,
        active: true,
      }
    : id === '00000000-0000-7000-8000-000000000001'
      ? { id, handle: '@system', display_name: 'Wrapt', avatar_url: null, active: true }
      : undefined;
}

// Match the directory's person key and freshness while keeping its imports lazy (ID2 D19).
function personQuery(api: PeopleApi, id: string) {
  return {
    ...auxQueryOptions({
      module: 'shell',
      name: 'person',
      params: { id },
      fetch: async (signal) => {
        const [{ getPeopleLoader }, { bindPeople }] = await Promise.all([
          import('./loader'),
          import('./purge'),
        ]);
        bindPeople(api);
        return {
          data: await getPeopleLoader(api).load({ id }, signal),
          response: new Response(null),
        };
      },
    }),
    staleTime: 5 * 60_000,
    gcTime: 30 * 60_000,
    refetchInterval: 5 * 60_000,
  };
}

/** The synchronous SDK hook shares `personQuery`'s key and freshness; its fetch loads on demand. */
export function usePerson(id: string | null | undefined) {
  const { api, user } = useRouter().options.context.shell;
  const known = knownPerson(user, id);
  const query = useQuery({
    ...personQuery(api, id ?? ''),
    enabled: !known && Boolean(id),
  });
  return {
    person: known ?? (query.isError ? undefined : query.data),
    isLoading: !known && Boolean(id) && query.isPending,
    isError: !known && query.isError,
  };
}

/** Small adapter lookups share person queries and coalesce in the directory's batch loader. */
export function usePeopleLookup(ids: readonly (string | null | undefined)[]): {
  people: ReadonlyMap<string, Person | null>;
  isLoading: boolean;
} {
  const { api, user } = useRouter().options.context.shell;
  const people = new Map<string, Person | null>();
  const missing: string[] = [];
  for (const id of new Set(ids)) {
    if (!id) continue;
    const known = knownPerson(user, id);
    if (known) people.set(id, known);
    else missing.push(id);
  }
  const queries = useQueries({ queries: missing.map((id) => personQuery(api, id)) });
  queries.forEach((query, index) => {
    const id = missing[index];
    if (id && !query.isError && query.data !== undefined) people.set(id, query.data);
  });
  return { people, isLoading: queries.some((query) => query.isPending) };
}

/**
 * Every active person in the directory. The query is in the shell's purged people family
 * (`shell/aux/people`), so an access change clears the names (ADR-0021).
 */
export function useAllPeople() {
  const { api } = useRouter().options.context.shell;
  return useQuery({
    ...auxQueryOptions({
      module: 'shell',
      name: 'people',
      params: { all: true },
      fetch: async (signal) => {
        const { loadAllPeople } = await import('./all-people');
        return { data: await loadAllPeople(api, signal), response: new Response(null) };
      },
    }),
    staleTime: 5 * 60_000,
    gcTime: 30 * 60_000,
    refetchInterval: 5 * 60_000,
  });
}
