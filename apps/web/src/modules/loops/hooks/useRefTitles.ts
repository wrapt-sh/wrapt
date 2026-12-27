import { useQuery } from '@tanstack/react-query';
import { refTitlesQuery, type ResolvedRefs } from '../requests';

type Resolved = ResolvedRefs['items'][number];

/** Entity titles by ref, as far as the viewer may read them; empty while loading. */
export function useRefTitles(refs: readonly string[]): ReadonlyMap<string, string> {
  const query = useQuery(refTitlesQuery(refs));
  const titles = new Map<string, string>();
  // The mocks answer `null` for a ref they do not know.
  for (const item of (query.data?.items ?? []) as (Resolved | null)[]) {
    if (item?.state === 'active' && item.title) {
      titles.set(item.ref, item.title);
      titles.set(item.canonical_ref, item.title);
    }
  }
  return titles;
}
