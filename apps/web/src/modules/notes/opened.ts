import { ApiError } from '@wrapt/api-client/query';
import { keepPreviousData, useQuery } from '@tanstack/react-query';
import { useEffect, useMemo } from 'react';
import { onVisitRecorded, useCurrentUser } from '@/shell/sdk';
import { invalidateOpened } from './invalidation';
import { openedQuery, PAGE_REF, pagesByRefQuery } from './requests';
import { useTreeUi } from './tree-state';
import type { OpenedPage } from './types';

/** The pages Recents shows in the sidebar, and the visits it reads so that unreadable ones leave enough. */
export const RECENT_ROWS = 5;
export const RECENT_VISITS = 15;
/** What the Library reads: the most one request gives. */
export const LIBRARY_VISITS = 50;

const NONE: readonly OpenedPage[] = [];

/** The rows by when they were opened: the server's time, or this tab's when that is later. */
export function byOpened(
  rows: readonly OpenedPage[],
  here: ReadonlyMap<string, number>,
): OpenedPage[] {
  return rows
    .map((row, index) => {
      const local = here.get(row.note.key) ?? 0;
      const server = Date.parse(row.opened_at);
      return local > server
        ? { at: local, index, row: { ...row, opened_at: new Date(local).toISOString() } }
        : { at: server, index, row };
    })
    .sort((a, b) => b.at - a.at || a.index - b.index)
    .map((entry) => entry.row);
}

/**
 * The pages this tab opened that are not among `rows`, the newest `limit` first: the server lists
 * only the newest visits, and a page reopened within five minutes keeps its old place there.
 */
export function openedOnlyHere(
  rows: readonly OpenedPage[],
  here: ReadonlyMap<string, number>,
  limit: number,
): string[] {
  const known = new Set(rows.map((row) => row.note.key));
  return [...here]
    .filter(([key]) => PAGE_REF.test(key) && !known.has(key))
    .sort((a, b) => b[1] - a[1])
    .slice(0, limit)
    .map(([key]) => key);
}

/**
 * The pages the person opened, newest first, at most `limit`. `hidden` when there is nothing to keep
 * for her: a guest has no visits, and the server refuses them to anyone it keeps none for.
 */
export function useOpenedPages(limit: number) {
  const guest = useCurrentUser().role === 'guest';
  const { ui } = useTreeUi();
  const query = useQuery({ ...openedQuery(limit), enabled: !guest });
  const items = query.data?.items ?? NONE;
  const missing = useMemo(() => openedOnlyHere(items, ui.opened, limit), [items, ui.opened, limit]);
  const extra = useQuery({
    ...pagesByRefQuery(missing),
    enabled: query.isSuccess && missing.length > 0,
    // While the refs change, the pages already found stay.
    placeholderData: keepPreviousData,
  });
  const found = extra.data?.items;
  const rows = useMemo(() => {
    const wanted = new Set(missing);
    const here = (found ?? [])
      .filter(({ note }) => wanted.has(note.key))
      .map(({ note }) => ({
        note,
        opened_at: new Date(ui.opened.get(note.key) ?? 0).toISOString(),
      }));
    return byOpened([...items, ...here], ui.opened).slice(0, limit);
  }, [items, found, missing, ui.opened, limit]);
  const hidden = guest || (query.error instanceof ApiError && query.error.kind === 'forbidden');
  return { query, rows, hidden };
}

/**
 * Keeps Recents current while a Notes screen is open: notes that this tab shows `currentKey`, and
 * reads the list again when the server has recorded a page. The Notes frame calls it once.
 */
export function useOpenedTracking(currentKey: string | undefined): void {
  const { update } = useTreeUi();
  useEffect(() => {
    if (currentKey === undefined) return;
    const key = currentKey.toUpperCase();
    update((previous) => ({
      ...previous,
      opened: new Map(previous.opened).set(key, Date.now()),
    }));
  }, [currentKey, update]);
  useEffect(
    () =>
      onVisitRecorded((ref) => {
        if (ref.startsWith('N-')) void invalidateOpened();
      }),
    [],
  );
}
