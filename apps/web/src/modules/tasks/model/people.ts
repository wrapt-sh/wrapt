import type { Person as DirectoryPerson } from '@/shell/sdk';

export interface Person {
  id: string;
  name: string;
}
export type PeopleLookup = ReadonlyMap<string, Pick<DirectoryPerson, 'display_name'> | null>;
type KnownPeople = readonly Person[] | PeopleLookup;

export function personLabel(
  id: string | null | undefined,
  viewer: Person,
  known: KnownPeople = [],
): string {
  if (id === null || id === undefined) return 'Unassigned';
  if (id === viewer.id) return 'Me';
  const name =
    'get' in known ? known.get(id)?.display_name : known.find((person) => person.id === id)?.name;
  return name && name !== id ? name : 'Unknown person';
}
export function peopleOptions(
  viewer: Person,
  seen: readonly (string | null | undefined)[],
  known: KnownPeople = [],
): { id: string | null; label: string }[] {
  const ids = new Set([viewer.id, ...seen.filter((id): id is string => typeof id === 'string')]);
  return [
    { id: null, label: 'Unassigned' },
    ...[...ids].map((id) => ({ id, label: personLabel(id, viewer, known) })),
  ];
}
