import type { PlatformApi } from '@/data/api';
import type { RefResolver } from '../../refs/types';
import type { CurrentUser } from '../../user';
import { matchLocal } from '../match';
import type { PaletteItem } from '../types';
import { resolvedRow } from './resolved';

/** The recent refs, newest first: where the palette's recents come from. */
export type RecentSource = (signal: AbortSignal) => Promise<readonly string[]>;

/** How many recents the palette shows. */
export const RECENT_LIMIT = 10;

/**
 * The person's visits on the server (`GET /api/v1/me/visits?project=all&limit=10`,
 * home-launchpad E8), the same list on every device. A guest has none and asks nothing.
 */
export function visitsSource(
  api: Pick<PlatformApi, 'listVisits'>,
  user: Pick<CurrentUser, 'role'>,
): RecentSource {
  return async (signal) => {
    if (user.role === 'guest') return [];
    const list = await api.listVisits({ project: 'all', limit: RECENT_LIMIT, signal });
    return list.items.map((item) => item.ref);
  };
}

/**
 * The recent refs, re-resolved for their current title and state (a revoked grant shows
 * "no access", not the old title). The server keeps refs only, never titles. A ref that is gone
 * (`unavailable`) or whose lookup fails is left out; when the list itself fails there are none.
 */
export async function loadRecentRows(
  source: RecentSource,
  resolver: RefResolver,
  signal: AbortSignal,
  /** Called with the rows settled so far (in recency order) each time one more settles. */
  onProgress?: (rows: PaletteItem[]) => void,
): Promise<PaletteItem[]> {
  let refs: readonly string[];
  try {
    refs = await source(signal);
  } catch {
    if (signal.aborted) throw new DOMException('aborted', 'AbortError');
    return [];
  }
  const settled: (PaletteItem | null | undefined)[] = refs.map(() => undefined);
  const current = () => settled.filter((row): row is PaletteItem => row != null);
  await Promise.all(
    refs.map(async (ref, index) => {
      try {
        const resolved = await resolver.resolve(ref, { signal });
        settled[index] =
          resolved.state === 'unavailable' ? null : resolvedRow('recent', 'recent', ref, resolved);
      } catch {
        if (signal.aborted) throw new DOMException('aborted', 'AbortError');
        settled[index] = null;
      }
      if (!signal.aborted) onProgress?.(current());
    }),
  );
  return current();
}

/**
 * Empty query: all recents. Otherwise those matching by the local rule on title, ref or subtitle.
 * The row of `exactRef` (the ref the query names, shown first as the exact-reference row) is left
 * out, so the palette never lists two rows with the same name.
 */
export function filterRecent(
  rows: readonly PaletteItem[],
  text: string,
  exactRef: string | null = null,
): PaletteItem[] {
  const query = text.trim();
  const candidates = exactRef === null ? rows : rows.filter((row) => row.ref !== exactRef);
  if (query === '') return [...candidates];
  const out: PaletteItem[] = [];
  for (const row of candidates) {
    const match = matchLocal([row.title, row.ref ?? '', row.subtitle ?? ''], query);
    if (!match) continue;
    out.push(match.ranges.length > 0 ? { ...row, highlights: match.ranges } : row);
  }
  return out;
}
