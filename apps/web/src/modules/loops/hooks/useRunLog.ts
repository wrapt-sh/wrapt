import { useQuery } from '@tanstack/react-query';
import { useEffect, useMemo, useRef, useState } from 'react';
import { fetchRunEventsAfter, RUN_LOG_PAGE, runEventsQuery } from '../requests';
import type { RunLogEntry } from '../types';

/** The entries of both reads once each, oldest first (`seq` is the key). */
export function mergeBySeq(...lists: readonly (readonly RunLogEntry[])[]): RunLogEntry[] {
  const bySeq = new Map<number, RunLogEntry>();
  for (const list of lists) for (const entry of list) bySeq.set(entry.seq, entry);
  return [...bySeq.values()].sort((a, b) => a.seq - b.seq);
}

export interface RunLog {
  status: 'pending' | 'error' | 'success';
  entries: RunLogEntry[];
  /** The last read was a full page: there may be more. */
  more: boolean;
  loadingMore: boolean;
  showMore: () => void;
}

/**
 * The log of a run (D12): the first page, then the pages "Show more" asks for by `after_seq`.
 * When the run changes (`changed` moves: a change frame refetched it) and the log is read to its
 * end, the entries after the last one are read and added, so the log never starts over. Only
 * the owner reads it (`enabled`): everyone else gets 404, so no request is sent.
 */
export function useRunLog(key: string, number: number, enabled: boolean, changed: number): RunLog {
  const first = useQuery({ ...runEventsQuery(key, number), enabled });
  const [extra, setExtra] = useState<RunLogEntry[]>([]);
  /** Whether the latest page read after the first was full; unset until one is read. */
  const [tailFull, setTailFull] = useState<boolean | undefined>(undefined);
  const [loadingMore, setLoadingMore] = useState(false);
  const busy = useRef(false);

  const entries = useMemo(() => mergeBySeq(first.data?.items ?? [], extra), [first.data, extra]);
  const more = tailFull ?? (first.data?.items.length ?? 0) >= RUN_LOG_PAGE;
  const lastSeq = entries.at(-1)?.seq ?? 0;

  const readMore = async (): Promise<void> => {
    if (busy.current) return;
    busy.current = true;
    setLoadingMore(true);
    try {
      const page = await fetchRunEventsAfter(key, number, lastSeq);
      setExtra((list) => mergeBySeq(list, page));
      setTailFull(page.length >= RUN_LOG_PAGE);
    } catch {
      // The next change or "Show more" tries again.
    } finally {
      busy.current = false;
      setLoadingMore(false);
    }
  };

  const seen = useRef<number | undefined>(undefined);
  useEffect(() => {
    if (!enabled || !first.isSuccess) return;
    const before = seen.current;
    seen.current = changed;
    if (before === undefined || before === changed || more) return;
    void readMore();
    // `readMore` closes over the latest `lastSeq`; the change is what triggers a read.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [enabled, first.isSuccess, changed]);

  return {
    status: first.status,
    entries,
    more: enabled && more,
    loadingMore,
    showMore: () => void readMore(),
  };
}
