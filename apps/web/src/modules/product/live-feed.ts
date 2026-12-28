import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { auxQueryOptions, moduleRequest } from '@/shell/sdk';
import { LIVE_REFRESH_MS } from './api';
import type { AdHocQuery, AdHocResult, LiveEvent, LiveResult } from './types';

/** The most events a feed keeps. */
export const LIVE_CAP = 200;
/** A poll that comes back with this many events may have missed some (20 a second at the poll rate). */
export const LIVE_PAGE = 100;

export interface LiveFilter {
  field: 'user_id' | 'account_id' | 'event' | 'property';
  op: 'eq';
  value: string;
}

interface Feed {
  events: LiveEvent[];
  cursor: string | null;
  /** The last poll filled its page: more than 20 events a second, so the list is a sample. */
  sampled: boolean;
}

/**
 * The live event feed (PRD-07 PA-FR-39, DT4b's `live` kind): the newest events of the namespace,
 * newest first, polled with the last cursor while `poll` holds; new events go on top and at most
 * 200 stay. A feed is one mounted component, so a different namespace or filter remounts it
 * (`key`). Ids of accounts and people arrive only for callers with `dc:analytics.pii`.
 */
export function useLiveFeed({
  namespace,
  filters = [],
  limit = LIVE_PAGE,
  poll,
  enabled = true,
}: {
  namespace?: string | undefined;
  filters?: readonly LiveFilter[];
  limit?: number;
  poll: boolean;
  enabled?: boolean;
}) {
  const [feedRef] = useState<{ current: Feed }>(() => ({
    current: { events: [], cursor: null, sampled: false },
  }));
  // The fetcher reads the feed only when the query runs (never during render).
  const query = useQuery({
    // eslint-disable-next-line react-hooks/refs
    ...auxQueryOptions<Feed>({
      module: 'product',
      name: 'live-feed',
      params: { namespace: namespace ?? null, filters, limit },
      fetch: async (signal) => {
        const after = feedRef.current.cursor;
        const body = {
          kind: 'live',
          ...(namespace ? { namespace } : {}),
          filters: [...filters],
          limit,
          ...(after === null ? {} : { after }),
        } as AdHocQuery;
        const result = await moduleRequest<AdHocResult>('POST', '/api/v1/analytics:query', {
          body,
          signal,
        });
        const answer = result.data;
        // An error answer passes through; the data layer raises it.
        if (answer === undefined || answer.kind !== 'live') return { ...result, data: undefined };
        const live: LiveResult = answer;
        const seen = new Set(feedRef.current.events.map((e) => e.uuid));
        const fresh = live.events.filter((e) => !seen.has(e.uuid));
        feedRef.current = {
          events: [...fresh, ...feedRef.current.events].slice(0, LIVE_CAP),
          cursor: live.cursor ?? after,
          sampled: after !== null && live.events.length >= limit,
        };
        return { ...result, data: feedRef.current };
      },
    }),
    enabled,
    refetchInterval: poll ? LIVE_REFRESH_MS : false,
    refetchIntervalInBackground: false,
    gcTime: 0,
  });
  return {
    events: query.data?.events ?? [],
    sampled: query.data?.sampled ?? false,
    isPending: query.isPending,
    isError: query.isError,
    error: query.error,
    /** When the newest answer came. */
    updatedAt: query.dataUpdatedAt,
  };
}
