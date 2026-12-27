import { QueryClient, QueryObserver, type QueryKey } from '@tanstack/query-core';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { attachToQueryClient, type Attachment, type RealtimeRegistry } from './attach.ts';
import { RealtimeClient } from './client.ts';
import { changeFrame, createMockRealtimeServer, type MockRealtimeServer } from './testing/index.ts';
import { auxKey, entityKey, listKey } from '../query/keys.ts';

// PF-18: a change frame refetches only the list variants whose answer can depend on the changed
// fields; everything else keeps the full collection refresh.

interface Row {
  ref: string;
  id: string;
  version: number;
  updated_at: string;
  title: string;
}
const row = (ref: string, version: number, title = ref): Row => ({
  ref,
  id: `id-${ref}`,
  version,
  updated_at: '2026-10-23T10:00:00Z',
  title,
});

const FILTERED = { filter: 'status' };
const PLAIN = { filter: 'none' };

let server: MockRealtimeServer;
let qc: QueryClient;
let client: RealtimeClient;
let attachment: Attachment;
const advance = (ms: number) => vi.advanceTimersByTimeAsync(ms);

const registry: RealtimeRegistry = {
  entityFor: (ref) => {
    if (ref.startsWith('D-')) return { module: 'crm', collection: 'deals' };
    if (ref.startsWith('TH-')) return { module: 'threads', collection: 'threads' };
    return undefined;
  },
  listDependsOn: (key) => {
    const params = key[3] as { filter?: string } | undefined;
    if (params?.filter === FILTERED.filter) return ['status', 'rank'];
    if (params?.filter === PLAIN.filter) return ['title'];
    return undefined;
  },
};

async function setup() {
  server = createMockRealtimeServer();
  qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  client = new RealtimeClient({
    url: 'ws://localhost/api/v1/ws',
    client: 'web/test',
    WebSocket: server.WebSocket,
    random: () => 0.5,
    onlineTarget: new EventTarget(),
    visibilityTarget: new EventTarget(),
  });
  attachment = attachToQueryClient(qc, client, registry);
  client.connect();
  await advance(0);
}

function observe<T>(queryKey: QueryKey, queryFn: () => Promise<T> | T) {
  const observer = new QueryObserver(qc, { queryKey, queryFn, staleTime: 30_000 });
  return observer.subscribe(() => undefined);
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date('2026-10-23T10:00:00Z'));
});
afterEach(() => {
  attachment.detach();
  qc.clear();
  vi.useRealTimers();
});

async function observeAll() {
  const filtered = vi.fn(() => ({ items: [row('D-1', 1)] }));
  const plain = vi.fn(() => ({ items: [row('D-1', 1)] }));
  const unknown = vi.fn(() => ({ items: [row('D-1', 1)] }));
  observe(entityKey('crm', 'D-1'), () => row('D-1', 1));
  observe(listKey('crm', 'deals', FILTERED), filtered);
  observe(listKey('crm', 'deals', PLAIN), plain);
  observe(listKey('crm', 'deals', { filter: 'other' }), unknown);
  await advance(1000);
  filtered.mockClear();
  plain.mockClear();
  unknown.mockClear();
  return { filtered, plain, unknown };
}

describe('precise list refresh (PF-18)', () => {
  it('refetches only variants that depend on a changed field and updates the row in all', async () => {
    await setup();
    const { filtered, plain, unknown } = await observeAll();
    const subs = server.subIds('entity:D-1', 'collection:deals');
    server.emit(
      changeFrame({
        ref: 'D-1',
        subs,
        version: 2,
        fields: ['title'],
        data: row('D-1', 2, 'New'),
      }),
    );
    expect(qc.getQueryState(listKey('crm', 'deals', FILTERED))?.isInvalidated).toBe(false);
    expect(qc.getQueryState(listKey('crm', 'deals', PLAIN))?.isInvalidated).toBe(true);
    expect(qc.getQueryState(listKey('crm', 'deals', { filter: 'other' }))?.isInvalidated).toBe(
      true,
    );
    await advance(250);
    expect(filtered).not.toHaveBeenCalled();
    expect(plain).toHaveBeenCalledTimes(1);
    expect(unknown).toHaveBeenCalledTimes(1);
  });

  it('refetches everything when a later frame in the window changes a filtered field', async () => {
    await setup();
    const { filtered, plain } = await observeAll();
    const subs = server.subIds('entity:D-1', 'collection:deals');
    server.emit(
      changeFrame({ ref: 'D-1', subs, version: 2, fields: ['title'], data: row('D-1', 2) }),
    );
    server.emit(
      changeFrame({ ref: 'D-1', subs, version: 3, fields: ['status'], data: row('D-1', 3) }),
    );
    await advance(250);
    expect(filtered).toHaveBeenCalledTimes(1);
    expect(plain).toHaveBeenCalledTimes(1);
  });

  it('refetches every variant for a frame without fields or without data', async () => {
    await setup();
    const { filtered, plain } = await observeAll();
    const subs = server.subIds('entity:D-1', 'collection:deals');
    server.emit(changeFrame({ ref: 'D-1', subs, version: 2, data: row('D-1', 2) }));
    server.emit(changeFrame({ ref: 'D-1', subs, version: 3, fields: ['title'] }));
    await advance(250);
    expect(filtered).toHaveBeenCalledTimes(1);
    expect(plain).toHaveBeenCalledTimes(1);
  });

  it('refetches every variant for a created frame', async () => {
    await setup();
    const { filtered, plain } = await observeAll();
    const subs = server.subIds('entity:D-1', 'collection:deals');
    server.emit(
      changeFrame({
        ref: 'D-1',
        subs,
        op: 'created',
        version: 2,
        fields: ['title'],
        data: row('D-1', 2),
      }),
    );
    await advance(250);
    expect(filtered).toHaveBeenCalledTimes(1);
    expect(plain).toHaveBeenCalledTimes(1);
  });

  it('refreshes an aggregate without declared dependencies on every change frame', async () => {
    await setup();
    const counts = vi.fn(() => ({ open: 1 }));
    observe(auxKey('threads', 'counts'), counts);
    await advance(1000);
    counts.mockClear();
    const subs = [server.subId('collection:threads') ?? ''];
    server.emit(
      changeFrame({
        ref: 'TH-1',
        subs,
        version: 2,
        fields: ['title'],
        data: row('TH-1', 2),
      }),
    );
    await advance(250);
    expect(counts).toHaveBeenCalledTimes(1);
  });
});
