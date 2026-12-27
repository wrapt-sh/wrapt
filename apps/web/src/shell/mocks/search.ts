import type { HighlightRange, SearchGroup, SearchItem, SearchProvider } from '../search/types';
import { abortError, delay } from './abort';
import type { CurrentUser } from '../user';
import type { FixtureEntity } from './fixtures';

export interface MockSearchProviderOptions {
  /** The caller; the server drops hits the caller cannot read, so the mock does too. */
  user: Pick<CurrentUser, 'role' | 'dataClasses'>;
  /** Fixed delay in ms (tests). Omit for the app's seeded jitter of 150 to 350 ms. */
  delayMs?: number;
  /** Seed of the jitter, so a session is repeatable. */
  seed?: number;
}

const DEFAULT_LIMIT = 5;
/** The fixture kind order is the ADR-0026 group order: work first, then knowledge, then CRM. */
const KIND_ORDER = [
  'task',
  'meeting',
  'thread',
  'loop',
  'note',
  'experiment',
  'company',
  'person',
  'campaign',
];

/** Case-insensitive occurrences of `needle` in `text`, as `[start, end)` UTF-16 offsets. */
function ranges(text: string | undefined, needle: string): HighlightRange[] {
  if (!text || !needle) return [];
  const haystack = text.toLowerCase();
  // toLowerCase can change the length of some strings; only index when it did not.
  if (haystack.length !== text.length) return [];
  const found: HighlightRange[] = [];
  let from = 0;
  for (;;) {
    const at = haystack.indexOf(needle, from);
    if (at < 0) break;
    found.push([at, at + needle.length]);
    from = at + needle.length;
  }
  return found;
}

function toItem(e: FixtureEntity, needle: string): SearchItem {
  return {
    ref: e.ref,
    kind: e.kind,
    title: e.title,
    ...(e.subtitle ? { subtitle: e.subtitle } : {}),
    ...(e.snippet ? { snippet: e.snippet } : {}),
    highlights: { title: ranges(e.title, needle), snippet: ranges(e.snippet, needle) },
    chip: { status: e.status },
  };
}

/** Small seeded generator (mulberry32) for the delay jitter. */
function jitter(seed: number): () => number {
  let a = seed;
  return () => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** A stand-in for `GET /api/v1/search` (ADR-0011 response shape) over the fictional fixtures. */
export function createMockSearchProvider({
  user,
  delayMs,
  seed = 7,
}: MockSearchProviderOptions): SearchProvider {
  const random = jitter(seed);
  return {
    async search(query, options) {
      const signal = options?.signal;
      await delay(options?.delayMs ?? delayMs ?? 150 + Math.round(random() * 200), signal);
      if (signal?.aborted) throw abortError();

      const needle = query.trim().toLowerCase();
      if (!needle) return { groups: [] };
      const limit = Math.max(0, options?.limit ?? DEFAULT_LIMIT);
      const { ENTITIES } = await import('./fixtures');

      const matches = ENTITIES.filter(
        (e) =>
          e.state !== 'deleted' &&
          // Post-filter like the resolver: a gated entity is neither listed nor counted.
          (!e.dataClass || (user.dataClasses ?? []).includes(e.dataClass)) &&
          (!options?.kinds || options.kinds.includes(e.kind)) &&
          [e.title, e.subtitle, e.snippet].some((t) => t?.toLowerCase().includes(needle)),
      );
      // Title hits first, then the rest, each in fixture order.
      const ranked = [
        ...matches.filter((e) => e.title.toLowerCase().includes(needle)),
        ...matches.filter((e) => !e.title.toLowerCase().includes(needle)),
      ];

      const groups: SearchGroup[] = [];
      for (const kind of KIND_ORDER) {
        const inKind = ranked.filter((e) => e.kind === kind);
        if (inKind.length === 0) continue;
        groups.push({
          kind,
          total_estimate: inKind.length,
          items: inKind.slice(0, limit).map((e) => toItem(e, needle)),
        });
      }
      return { groups };
    },
  };
}
