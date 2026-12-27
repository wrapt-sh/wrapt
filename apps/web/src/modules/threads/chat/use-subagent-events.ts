import { toApiError } from '@wrapt/api-client/query';
import type { StreamChunk } from '@wrapt/api-client/realtime';
import { useQuery } from '@tanstack/react-query';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { auxQueryOptions } from '@/shell/sdk';
import { fetchEvents } from '../requests';
import type { ThreadEventV1 } from '../types';
import { asEvents, isEvent, mergeEvents, pointerOffset } from './events';
import {
  fetchEventRange,
  outputTopic,
  useOptionalStream,
  type ThreadEventsStatus,
} from './use-thread-events';

/*
 * The events of one subagent (TC7): its history from `GET /events?subagent=<id>` in pages, then
 * the live ones from the thread's own output channel, which carries every event of the thread.
 * The channel's buffer is shared by topic, so the view adds no second subscription; it keeps the
 * events whose `parent` is the subagent and the two events of its own call.
 */

const noop = (): void => undefined;

/**
 * An event of the subagent, or one of the two of its own call (`tool.started` and `.completed`),
 * whoever made the call: the main agent, or the subagent a nested one runs in.
 */
export function belongsToSubagent(event: ThreadEventV1, id: string): boolean {
  if (event.parent === id) return true;
  return (
    (event.kind === 'tool.started' || event.kind === 'tool.completed') && event.data.call_id === id
  );
}

export interface SubagentEvents {
  events: ThreadEventV1[];
  status: ThreadEventsStatus;
  retry: () => void;
}

export function useSubagentEvents(key: string, id: string): SubagentEvents {
  const scope = `${key}:${id}`;
  const history = useQuery({
    ...auxQueryOptions<{ events: ThreadEventV1[]; head: number }>({
      module: 'threads',
      name: 'subagent.history',
      params: scope,
      fetch: async (signal) => {
        const events: ThreadEventV1[] = [];
        let head = 0;
        let next: number | null | undefined = 1;
        while (next !== null && next !== undefined) {
          const page = await fetchEvents(key, { from: next, limit: 200, subagent: id }, signal);
          events.push(...asEvents(page.events));
          head = Math.max(head, page.head);
          next = page.next_from;
        }
        return { data: { events, head }, response: new Response() };
      },
    }),
    staleTime: Infinity,
    gcTime: 30_000,
    retry: false,
  });
  const [extra, setExtra] = useState<{ scope: string; events: ThreadEventV1[] }>({
    scope,
    events: [],
  });
  const add = useCallback(
    (events: readonly ThreadEventV1[]) => {
      const mine = events.filter((e) => belongsToSubagent(e, id));
      if (mine.length === 0) return;
      setExtra((prev) => ({
        scope,
        events: mergeEvents(prev.scope === scope ? prev.events : [], mine),
      }));
    },
    [scope, id],
  );

  const ready = history.isSuccess;
  const base = useMemo(
    () => mergeEvents(history.data?.events ?? [], extra.scope === scope ? extra.events : []),
    [history.data, extra, scope],
  );
  const head = Math.max(history.data?.head ?? 0, base.at(-1)?.seq ?? 0);
  const stream = useOptionalStream(outputTopic(key), {
    ...(ready ? { from: head + 1 } : {}),
    fetchRange: async (a, b): Promise<readonly StreamChunk[]> =>
      (await fetchEventRange(key, a, b)).map((event) => ({ offset: event.seq, data: event })),
  });
  const streamEvents = useMemo(
    () => stream.chunks.map((c) => c.data).filter(isEvent),
    [stream.chunks],
  );
  const events = useMemo(
    () =>
      mergeEvents(
        base,
        streamEvents.filter((e) => belongsToSubagent(e, id)),
      ),
    [base, streamEvents, id],
  );
  const lastSeq = useRef(0);
  useEffect(() => {
    lastSeq.current = head;
  }, [head]);

  // A chunk over 7,500 bytes arrives as a pointer: the event is fetched by its offset.
  const asked = useRef(new Set<string>());
  useEffect(() => {
    for (const chunk of stream.chunks) {
      const offset = pointerOffset(chunk.data);
      const mark = `${scope}:${String(offset)}`;
      if (offset === undefined || asked.current.has(mark)) continue;
      asked.current.add(mark);
      void fetchEvents(key, { after: offset - 1, limit: 1 })
        .then((page) => {
          add(asEvents(page.events));
        })
        .catch(() => {
          asked.current.delete(mark);
        });
    }
  }, [stream.chunks, key, scope, add]);

  // A socket that comes up after the history: take what it could not replay.
  useEffect(() => {
    if (!ready || stream.status !== 'live') return;
    const controller = new AbortController();
    void fetchEventRange(key, lastSeq.current + 1, Number.MAX_SAFE_INTEGER, controller.signal, id)
      .then(add)
      .catch(noop);
    return () => {
      controller.abort();
    };
  }, [ready, stream.status, key, id, add]);

  const httpStatus = history.isError ? toApiError(history.error).status : undefined;
  const forbidden = stream.status === 'forbidden' || httpStatus === 403 || httpStatus === 404;
  const state: ThreadEventsStatus = ready ? 'ready' : history.isError ? 'error' : 'loading';
  return {
    events: forbidden ? [] : events,
    status: forbidden ? 'forbidden' : state,
    retry: () => {
      void history.refetch();
    },
  };
}
