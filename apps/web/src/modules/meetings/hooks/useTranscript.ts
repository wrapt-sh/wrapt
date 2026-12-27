import { keepPreviousData, useQuery, useQueryClient } from '@tanstack/react-query';
import { useEffect, useState } from 'react';
import { transcriptQuery } from '../requests';
import type { Segment, Speaker, Transcript } from '../types';

/** A transcript is read in windows of 500 lines; no transcript is longer than this many windows. */
const MAX_WINDOWS = 100;

export interface TranscriptLines {
  segments: readonly Segment[];
  speakers: readonly Speaker[];
  captureId: string | undefined;
  /** The first window is on its way. */
  loading: boolean;
  failed: boolean;
  /** A later window could not be read; what is shown is a part. */
  partial: boolean;
  retry: () => void;
}

/**
 * The lines of one capture, every window of it. The first window renders at once; the others are
 * read one after the other behind it (the API cuts a long transcript and says where to go on with
 * `next_from_ms`). A line is in two windows when it spans the cut, so lines are kept by `seq`.
 */
export function useTranscript(
  key: string,
  window: { capture?: string | undefined; speaker?: string | undefined },
  enabled: boolean,
): TranscriptLines {
  const queryClient = useQueryClient();
  const first = useQuery({
    ...transcriptQuery(key, window),
    enabled,
    // Another speaker or note keeps the lines on screen until its own arrive.
    placeholderData: keepPreviousData,
  });
  // Bumped by a retry: later windows are read again even when the first one came back unchanged.
  const [attempt, setAttempt] = useState(0);
  const [rest, setRest] = useState<{ of: Transcript; segments: Segment[]; failed: boolean }>();
  // The lines of the previous speaker or note are only a placeholder: no further windows for them.
  const data = first.isPlaceholderData ? undefined : first.data;
  const shown = first.data;

  useEffect(() => {
    if (!enabled || !data) return;
    const run = { cancelled: false };
    const stopped = (): boolean => run.cancelled;
    void (async () => {
      const extra: Segment[] = [];
      let from: number | null | undefined = data.next_from_ms;
      let failed = false;
      let windows = 0;
      while (typeof from === 'number' && windows < MAX_WINDOWS && !stopped()) {
        windows += 1;
        try {
          const page: Transcript = await queryClient.query(
            transcriptQuery(key, { ...window, fromMs: from }),
          );
          extra.push(...page.segments);
          const next: number | null | undefined = page.next_from_ms;
          from = typeof next === 'number' && next > from ? next : undefined;
        } catch {
          failed = true;
          break;
        }
        if (!stopped()) setRest({ of: data, segments: [...extra], failed: false });
      }
      if (!stopped()) setRest({ of: data, segments: extra, failed });
    })();
    return () => {
      run.cancelled = true;
    };
    // `window` is spread into the query key; its members are what matters.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [data, enabled, key, queryClient, window.capture, window.speaker, attempt]);

  const more = rest?.of === data ? rest : undefined;
  const segments: Segment[] = [];
  if (shown) {
    const seen = new Set<number>();
    for (const s of [...shown.segments, ...(more?.segments ?? [])]) {
      if (seen.has(s.seq)) continue;
      seen.add(s.seq);
      segments.push(s);
    }
  }
  return {
    segments,
    speakers: shown?.speakers ?? [],
    captureId: shown?.capture_id,
    loading: enabled && first.isPending,
    failed: first.isError,
    partial: more?.failed === true,
    retry: () => {
      if (first.isError) void first.refetch();
      setAttempt((n) => n + 1);
    },
  };
}
