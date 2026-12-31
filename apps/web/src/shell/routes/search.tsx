import { getRouteApi, stripSearchParams } from '@tanstack/react-router';
import { z } from 'zod';
import { listed, useThings } from '@/shell/plugins/things';
import { PlaceholderPage } from './placeholder';

export const SEARCH_KINDS = [
  'all',
  'task',
  'meeting',
  'thread',
  'loop',
  'note',
  'experiment',
  'company',
  'person',
] as const;

export const SEARCH_DEFAULTS = { q: '', kind: 'all' } as const;

/** `q` and `kind`; a bad value falls back to its default, and defaults are stripped from the URL. */
export const searchSearchSchema = z.object({
  // TanStack's default search parser JSON-parses `?q=2026` into a number (and `?q=true` into a
  // boolean), so numbers and booleans from an external URL are read back as text.
  q: z
    .union([z.string(), z.number(), z.boolean()])
    .transform(String)
    .catch(SEARCH_DEFAULTS.q)
    .default(SEARCH_DEFAULTS.q),
  kind: z.enum(SEARCH_KINDS).catch(SEARCH_DEFAULTS.kind).default(SEARCH_DEFAULTS.kind),
});
export type SearchPageSearch = z.infer<typeof searchSearchSchema>;

const searchApi = getRouteApi('/search');

function SearchPage() {
  const { q, kind } = searchApi.useSearch();
  const things = useThings(['meetings', 'notes']).map((thing) => thing.many);
  return (
    <PlaceholderPage>
      <p>
        {q
          ? `Results for “${q}”`
          : `Type in the search box to find ${listed(['work', ...things], 'and')}.`}
        {kind === 'all' ? '' : ` in ${kind}`}
      </p>
      <p>The full results page arrives with the search service.</p>
    </PlaceholderPage>
  );
}

/** `/search` */
export const searchRouteOptions = {
  component: SearchPage,
  validateSearch: searchSearchSchema,
  // The root route's `peek` is part of every route's search type.
  search: {
    middlewares: [
      stripSearchParams<SearchPageSearch & { peek?: string | undefined }>(SEARCH_DEFAULTS),
    ],
  },
  staticData: { title: 'Search', icon: 'search' },
};
