import { auxKey, listKey, unwrap, type FetchResultLike } from '@wrapt/api-client/query';
import type { QueryKey } from '@tanstack/react-query';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  actionItemsQuery,
  meetingListQuery,
  meetingSearchQuery,
  newActionItemsQuery,
  recorderQuery,
  seriesListQuery,
  shareMeeting,
  unshareMeeting,
  upcomingMeetingsQuery,
} from './requests';

interface Sent {
  method: string;
  path: string;
  query: Record<string, unknown> | undefined;
  body?: unknown;
  pathParams?: Record<string, string> | undefined;
  idempotencyKey?: string | undefined;
  ifMatch?: string | undefined;
}
const sent: Sent[] = [];

// The transport is a spy; the factories only name the key and the fetcher.
vi.mock('@/shell/sdk', () => {
  const options = <T>(
    queryKey: QueryKey,
    fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>,
  ) => ({
    queryKey,
    queryFn: async ({ signal }: { signal: AbortSignal }) => unwrap(await fetch(signal)),
  });
  return {
    moduleRequest: vi.fn(
      (
        method: string,
        path: string,
        init?: {
          query?: Record<string, unknown>;
          body?: unknown;
          pathParams?: Record<string, string>;
          idempotencyKey?: string;
          ifMatch?: string;
        },
      ) => {
        sent.push({
          method,
          path,
          query: init?.query,
          body: init?.body,
          pathParams: init?.pathParams,
          idempotencyKey: init?.idempotencyKey,
          ifMatch: init?.ifMatch,
        });
        const data = path.endsWith('/search')
          ? { groups: [] }
          : path.endsWith('/recorder')
            ? { connections: [] }
            : { items: [], next_cursor: null };
        return Promise.resolve({ data, response: new Response(null, { status: 200 }) });
      },
    ),
    listQueryOptions: <T>(args: {
      module: 'meetings';
      collection: string;
      params?: unknown;
      fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>;
    }) => options(listKey(args.module, args.collection, args.params), args.fetch),
    auxQueryOptions: <T>(args: {
      module: 'meetings';
      name: string;
      params?: unknown;
      fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>;
    }) => options(auxKey(args.module, args.name, args.params), args.fetch),
  };
});

type Read = { queryKey: QueryKey; queryFn: unknown };

/** Runs the query's fetcher and returns the request it sent. */
async function run(options: Read): Promise<Sent> {
  sent.length = 0;
  const queryFn = options.queryFn as (ctx: { signal: AbortSignal }) => Promise<unknown>;
  await queryFn({ signal: new AbortController().signal });
  const request = sent[0];
  if (!request) throw new Error('no request sent');
  return request;
}

beforeEach(() => {
  sent.length = 0;
});

describe('reads carry the current project while isolation is on (ADR-0112)', () => {
  const reads: [string, (project?: string) => Read, string][] = [
    ['the meetings list', (p) => meetingListQuery({}, undefined, p), '/api/v1/meetings'],
    ['the upcoming meetings', (p) => upcomingMeetingsQuery(p), '/api/v1/meetings'],
    [
      'the action items',
      (p) => actionItemsQuery({ owner: 'me' }, undefined, p),
      '/api/v1/meetings/action-items',
    ],
    ['the new action items', (p) => newActionItemsQuery(p), '/api/v1/meetings/action-items'],
    ['the series list', (p) => seriesListQuery(p), '/api/v1/meetings/series'],
    ['the recorder', (p) => recorderQuery(p), '/api/v1/meetings/recorder'],
    ['the meeting search', (p) => meetingSearchQuery('pricing', p), '/api/v1/search'],
  ];

  it.each(reads)('%s sends project', async (_name, make, path) => {
    const request = await run(make('halcyon'));
    expect(request.method).toBe('GET');
    expect(request.path).toBe(path);
    expect(request.query?.project).toBe('halcyon');
  });

  it.each(reads)('%s sends nothing while isolation is off', async (_name, make) => {
    const request = await run(make(undefined));
    expect(request.query?.project).toBeUndefined();
  });

  it('keeps one cache entry per project and the old keys while it is off', () => {
    expect(meetingListQuery({}, undefined, 'halcyon').queryKey).not.toEqual(
      meetingListQuery({}, undefined, 'default').queryKey,
    );
    expect(meetingListQuery({ when: 'upcoming' }).queryKey).toEqual(
      listKey('meetings', 'meetings', { when: 'upcoming' }),
    );
    expect(actionItemsQuery({}, 'c1').queryKey).toEqual(
      listKey('meetings', 'action_items', { cursor: 'c1' }),
    );
    expect(seriesListQuery().queryKey).toEqual(auxKey('meetings', 'series-list', {}));
    expect(recorderQuery().queryKey).toEqual(auxKey('meetings', 'recorder'));
    expect(recorderQuery('halcyon').queryKey).toEqual(
      auxKey('meetings', 'recorder', { project: 'halcyon' }),
    );
    expect(meetingSearchQuery('pricing').queryKey).toEqual(
      auxKey('meetings', 'search', { q: 'pricing' }),
    );
  });
});

describe('share and unshare (PJ4S)', () => {
  it('shareMeeting posts the project slug with an idempotency key and no If-Match', async () => {
    sent.length = 0;
    await shareMeeting('M-41', 'halcyon', 'idem-1');
    expect(sent[0]).toMatchObject({
      method: 'POST',
      path: '/api/v1/meetings/{key}:share',
      pathParams: { key: 'M-41' },
      body: { project: 'halcyon' },
      idempotencyKey: 'idem-1',
    });
    expect(sent[0]?.ifMatch).toBeUndefined();
  });

  it('unshareMeeting posts to :unshare and makes a key when none is given', async () => {
    sent.length = 0;
    await unshareMeeting('M-41', 'halcyon');
    expect(sent[0]).toMatchObject({
      method: 'POST',
      path: '/api/v1/meetings/{key}:unshare',
      body: { project: 'halcyon' },
    });
    expect(sent[0]?.idempotencyKey).toEqual(expect.any(String));
    expect(sent[0]?.idempotencyKey).not.toBe('');
  });
});
