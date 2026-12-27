import { useQueries, useQuery } from '@tanstack/react-query';
import { useMemo, useState } from 'react';
import { filtersOfSearch, listKeep, type ListKeep } from '../search-params';
import { meetingListQuery, meetingQuery, meetingSearchQuery } from '../requests';
import { useCurrentUser, useProjectSlug } from '@/shell/sdk';
import {
  companiesOf,
  type MeetingDetail,
  type MeetingFilters,
  type MeetingSummary,
  type SearchHit,
} from '../types';
import { anchorSeconds, searchTerms } from '../format';

/** One row of the Calls list: the meeting and, in a search, the best moment that matched. */
export interface CallRowData {
  meeting: MeetingSummary;
  hit?: { seconds: number; text: string } | undefined;
}

/** The moment of a hit with a line: a transcript window carries the line as its snippet. */
function momentOf(hit: SearchHit): { seconds: number; text: string } | undefined {
  const seconds = anchorSeconds(hit.anchor);
  if (seconds === undefined) return undefined;
  // A chapter or a decision has no line: its own text is the title, with the meeting as subtitle.
  return { seconds, text: hit.snippet ? hit.snippet : hit.title };
}

/**
 * Whether a meeting read on its own passes the filters (the list does that on the server). The
 * language and the open action items are not decided here: the server's predicate counts finished
 * tasks and the meeting's languages, which the client does not see (see `onServer`).
 */
function matchesFilters(
  meeting: MeetingSummary | MeetingDetail,
  filters: MeetingFilters,
  viewerId: string,
): boolean {
  const detail = 'people' in meeting ? meeting : undefined;
  const day = (meeting.started_at ?? meeting.scheduled_start ?? '').slice(0, 10);
  const companies = detail ? companiesOf(detail) : [];
  const who = filters.participant === 'me' ? viewerId : filters.participant?.toLowerCase();
  return (
    (filters.kind === undefined || meeting.kind === filters.kind) &&
    (filters.category === undefined || meeting.category === filters.category) &&
    (filters.platform === undefined || meeting.platform === filters.platform) &&
    (filters.company === undefined || companies.some((c) => c.ref === filters.company)) &&
    (filters.topic === undefined ||
      detail?.topics.some((t) => t.slug === filters.topic) === true) &&
    (filters.series === undefined || meeting.series?.id === filters.series) &&
    (filters.from === undefined || day >= filters.from) &&
    (filters.to === undefined || (day !== '' && day <= filters.to)) &&
    (who === undefined ||
      detail?.people.some((p) => p.user_id === who || (p.email ?? '').toLowerCase() === who) ===
        true)
  );
}

/**
 * The Calls list (D23): `GET /meetings` with the chip's filters, a page at a time (the caller asks
 * for more), and, with a search text, only the meetings `GET /search?kinds=meeting` found, each
 * with the first transcript moment that matched.
 */
export function useCallsList(list: ListKeep) {
  const q = list.q;
  const project = useProjectSlug();
  const which = JSON.stringify(listKeep({ ...list, q: undefined }));
  // A new chip, filter or project starts from the first page: cursors of another project's list
  // would be sent to this one.
  const identity = JSON.stringify([project ?? null, which]);
  const [cursors, setCursors] = useState<{ identity: string; list: string[] }>({
    identity,
    list: [],
  });
  // Adjusted while rendering (not in an effect): React renders again straight away.
  if (cursors.identity !== identity) setCursors({ identity, list: [] });
  const pageCursors = cursors.identity === identity ? cursors.list : [];
  const filters = useMemo(() => filtersOfSearch(JSON.parse(which) as ListKeep), [which]);
  const pages = useQueries({
    queries: [undefined, ...pageCursors].map((cursor) =>
      meetingListQuery(filters, cursor, project),
    ),
  });
  const last = pages.at(-1);
  const nextCursor = last?.data?.next_cursor ?? null;

  const viewer = useCurrentUser();
  const text = (q ?? '').trim();
  const searching = text !== '';
  // The language and the open action items are the server's to judge: a hit counts only when the
  // filtered list holds it, so the pages are read to the end while a search runs.
  const onServer =
    searching && (filters.language !== undefined || filters.has_open_action_items !== undefined);
  const lastDone = last?.isSuccess === true;

  if (onServer && lastDone && nextCursor !== null && !pageCursors.includes(nextCursor)) {
    setCursors({ identity, list: [...pageCursors, nextCursor] });
  }
  const search = useQuery({ ...meetingSearchQuery(text, project), enabled: searching });

  const items = useMemo(() => pages.flatMap((p) => p.data?.items ?? []), [pages]);
  // The best hit of each meeting, in the order the search ranks them.
  const best = useMemo(() => {
    const found = new Map<string, SearchHit>();
    for (const hit of search.data ?? []) {
      const seen = found.get(hit.ref);
      // A line beats a title hit; the first moment of a kind wins.
      if (!seen || (!momentOf(seen) && momentOf(hit))) found.set(hit.ref, hit);
    }
    return found;
  }, [search.data]);
  // A hit may be on a page of the list that is not loaded: the meeting is read as its own page does.
  const loaded = useMemo(() => new Set(items.map((m) => m.key)), [items]);
  const missing = searching && !onServer ? [...best.keys()].filter((key) => !loaded.has(key)) : [];
  const extra = useQueries({ queries: missing.map((key) => meetingQuery(key)) });
  const extras = extra.map((e) => e.data);

  // Not memoised: it reads the extra queries, which change as each meeting arrives, and is cheap.
  const rows = ((): CallRowData[] => {
    if (!searching) return items.map((meeting) => ({ meeting }));
    const byKey = new Map<string, MeetingSummary>(items.map((m) => [m.key, m]));
    missing.forEach((key, i) => {
      const meeting = extras[i];
      if (meeting && matchesFilters(meeting, filters, viewer.id)) byKey.set(key, meeting);
    });
    const out: CallRowData[] = [];
    for (const [key, hit] of best) {
      const meeting = byKey.get(key);
      if (meeting) out.push({ meeting, hit: momentOf(hit) });
    }
    return out;
  })();

  const first = pages[0];
  const waiting =
    searching &&
    (search.isPending || extra.some((e) => e.isPending) || (onServer && nextCursor !== null));
  return {
    rows,
    items,
    status: first?.isError ? 'error' : first?.data ? 'success' : 'pending',
    searchFailed: searching && search.isError,
    waiting,
    terms: searchTerms(q),
    hasMore: !searching && nextCursor !== null,
    more: () => {
      if (nextCursor !== null) setCursors({ identity, list: [...pageCursors, nextCursor] });
    },
    refetch: () => {
      void first?.refetch();
      if (searching) void search.refetch();
    },
  } as const;
}
