import { toApiError } from '@wrapt/api-client/query';
import {
  channelTopic,
  sharedStream,
  type StreamChunk,
  type StreamOptions,
  type StreamSnapshot,
} from '@wrapt/api-client/realtime';
import { useOptionalRealtimeClient } from '@wrapt/api-client/realtime/react';
import { useQuery } from '@tanstack/react-query';
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import { auxQueryOptions } from '@/shell/sdk';
import { fetchEvents } from '../requests';
import type { ThreadEventV1 } from '../types';
import { reduceDeltas, type Deltas } from './deltas';
import { asEvents, isEvent, mergeEvents, pointerOffset } from './events';

/*
 * The chat stream (AG6b D5): the REST history in pages, then the persisted channel
 * `channel:thread:TH-n/output` from `lastSeq + 1`. Events are merged by `seq`; a gap or a
 * non-ACL resync is repaired through `fetchRange` over `/events`; a pointer chunk (data over
 * 7,500 bytes) is fetched by its offset; a revoked stream replaces the view. An `unsupported`
 * error leaves the store live and empty, so the history stays.
 */

const PAGE = 200;

const noop = (): void => undefined;
const EMPTY: StreamSnapshot = { chunks: [], status: 'connecting' };

/**
 * `useStream` that also works without a `RealtimeProvider` (a story, a screen test before the
 * socket exists): then the snapshot stays empty.
 */
export function useOptionalStream<T>(topic: string, options: StreamOptions<T>): StreamSnapshot<T> {
  const client = useOptionalRealtimeClient();
  const store = useMemo(
    () => (client ? sharedStream<T>(client, topic, options) : undefined),
    // One buffer per topic is shared by all consumers; the options are kept current below.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [client, topic],
  );
  useEffect(() => {
    store?.setOptions(options);
    store?.requestFrom(options.from);
  });
  return useSyncExternalStore(
    store?.subscribe ?? (() => noop),
    store?.getSnapshot ?? (() => EMPTY as StreamSnapshot<T>),
  );
}

export const outputTopic = (key: string) => channelTopic('thread', key.toUpperCase(), 'output');
export const deltaTopic = (key: string) => channelTopic('thread', key.toUpperCase(), 'delta');

/** Pages `/events` from `from` (inclusive) while `next_from` is within `to`. */
export async function fetchEventRange(
  key: string,
  from: number,
  to: number = Number.MAX_SAFE_INTEGER,
  signal?: AbortSignal,
  /** A subagent's tool-use id (TC7): only its events and the two of its own call. */
  subagent?: string,
): Promise<ThreadEventV1[]> {
  const out: ThreadEventV1[] = [];
  let next: number | null | undefined = from;
  while (next !== null && next !== undefined && next <= to) {
    const page = await fetchEvents(
      key,
      { from: next, limit: PAGE, ...(subagent === undefined ? {} : { subagent }) },
      signal,
    );
    for (const event of asEvents(page.events)) if (event.seq <= to) out.push(event);
    next = page.next_from;
  }
  return out;
}

export type ThreadEventsStatus = 'loading' | 'ready' | 'error' | 'forbidden';

export interface ThreadEvents {
  events: ThreadEventV1[];
  status: ThreadEventsStatus;
  /** Loads the history again after an `error`. */
  retry: () => void;
}

export function useThreadEvents(key: string): ThreadEvents {
  const history = useQuery({
    ...auxQueryOptions<ThreadEventV1[]>({
      module: 'threads',
      name: 'chat.history',
      params: key,
      fetch: async (signal) => ({
        data: await fetchEventRange(key, 1, Number.MAX_SAFE_INTEGER, signal),
        response: new Response(),
      }),
    }),
    staleTime: Infinity,
    gcTime: 30_000,
    retry: false,
  });
  const [extra, setExtra] = useState<{ key: string; events: ThreadEventV1[] }>({
    key,
    events: [],
  });
  const add = useCallback(
    (events: readonly ThreadEventV1[]) => {
      if (events.length === 0) return;
      setExtra((prev) => ({
        key,
        events: mergeEvents(prev.key === key ? prev.events : [], events),
      }));
    },
    [key],
  );

  const ready = history.isSuccess;
  const historyEvents = history.data;
  const extraEvents = extra.key === key ? extra.events : undefined;
  const base = useMemo(
    () => mergeEvents(historyEvents ?? [], extraEvents ?? []),
    [historyEvents, extraEvents],
  );
  const from = ready ? (base.at(-1)?.seq ?? 0) + 1 : undefined;
  const stream = useOptionalStream(outputTopic(key), {
    ...(from === undefined ? {} : { from }),
    fetchRange: async (a, b): Promise<readonly StreamChunk[]> =>
      (await fetchEventRange(key, a, b)).map((event) => ({ offset: event.seq, data: event })),
  });

  const streamEvents = useMemo(
    () => stream.chunks.map((c) => c.data).filter(isEvent),
    [stream.chunks],
  );
  const events = useMemo(() => mergeEvents(base, streamEvents), [base, streamEvents]);
  const lastSeq = useRef(0);
  useEffect(() => {
    lastSeq.current = events.at(-1)?.seq ?? 0;
  }, [events]);

  // Pointer chunks: the event is fetched by its offset (`after=offset-1&limit=1`).
  const asked = useRef(new Set<string>());
  useEffect(() => {
    for (const chunk of stream.chunks) {
      const offset = pointerOffset(chunk.data);
      const id = `${key}:${String(offset)}`;
      if (offset === undefined || asked.current.has(id)) continue;
      asked.current.add(id);
      void fetchEvents(key, { after: offset - 1, limit: 1 })
        .then((page) => {
          add(asEvents(page.events));
        })
        .catch(() => {
          asked.current.delete(id);
        });
    }
  }, [stream.chunks, key, add]);

  // A socket that comes up (or comes back) after the history: take what it could not replay.
  useEffect(() => {
    if (!ready || stream.status !== 'live') return;
    const controller = new AbortController();
    void fetchEventRange(key, lastSeq.current + 1, Number.MAX_SAFE_INTEGER, controller.signal)
      .then(add)
      .catch(noop);
    return () => {
      controller.abort();
    };
  }, [ready, stream.status, key, add]);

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

/** The partial agent text and tool output of the ephemeral delta channel (D2.5, D5). */
export function useThreadDeltas(key: string): Deltas {
  const stream = useOptionalStream(deltaTopic(key), {});
  return useMemo(() => reduceDeltas(stream.chunks), [stream.chunks]);
}
