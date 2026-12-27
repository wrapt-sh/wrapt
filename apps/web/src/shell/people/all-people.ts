import { unwrap } from '@wrapt/api-client/query';
import { searchPeople, type PeopleApi, type Person } from './api';
import { bindPeople } from './purge';

/** Pages of 50; a directory beyond this many pages is cut (a guard, not a design limit). */
const MAX_PAGES = 20;

/** Every active person, page by page, for pickers that list the whole directory. */
export async function loadAllPeople(api: PeopleApi, signal: AbortSignal): Promise<Person[]> {
  bindPeople(api);
  const people: Person[] = [];
  let cursor: string | undefined;
  for (let page = 0; page < MAX_PAGES; page++) {
    const result = unwrap(
      await searchPeople(api, { limit: 50, ...(cursor ? { cursor } : {}) }, signal),
    );
    people.push(...result.items.filter((person) => person.active));
    if (!result.next_cursor) break;
    cursor = result.next_cursor;
  }
  return people;
}
