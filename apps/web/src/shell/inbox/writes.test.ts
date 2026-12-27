import { listKey } from '@wrapt/api-client/query';
import { onlineManager } from '@tanstack/react-query';
import { afterEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { createUnavailableApi } from '@/data/api';
import { setDataLayer } from '@/data/current';
import { takeNotifications } from '@/data/notify';
import { deferred, makeLayer, ok, problem } from '@/test/data-layer';
import type { InboxItem, BatchBody } from './api';
import { rowsForTab } from './rows';
import { createSeenTracker } from './seen';
import { snoozePresets } from './snooze';
import { createInboxWrites } from './writes';

afterEach(() => {
  setDataLayer(undefined);
  takeNotifications();
  onlineManager.setOnline(true);
  vi.restoreAllMocks();
  vi.useRealTimers();
});
const item = (id: string, fields: Partial<InboxItem> = {}) =>
  ({ id, version: 1, group_count: 1, done_allowed: true, seen_at: null, ...fields }) as InboxItem;

describe('Inbox write queue @SHL-FR-53 @SHL-FR-54 @SHL-FR-55', () => {
  it.each(['done', 'snooze', 'seen', 'unread'] as const)(
    'keeps %s overlays outside cache until invalidation settles',
    async (action) => {
      const { layer, queryClient } = makeLayer();
      const invalidation = deferred<undefined>();
      const invalidate = vi
        .spyOn(layer.readEpochs, 'invalidate')
        .mockReturnValue(invalidation.promise);
      const sent = deferred<ReturnType<typeof ok>>();
      const api = createUnavailableApi({
        request: vi.fn(() => sent.promise) as ReturnType<typeof createUnavailableApi>['request'],
      });
      const writes = createInboxWrites({ api });
      const rows = rowsForTab([item('a')], 'all');
      const key = listKey('shell', 'inbox', { tab: 'all' });
      const data = { pages: [{ items: [required(rows[0]).item] }], pageParams: [null] };
      queryClient.setQueryData(key, data);
      const result = writes.runWrite({
        action,
        rows,
        idempotencyKey: 'stable',
        until: new Date('2026-10-25T09:00:00Z'),
      });
      expect(writes.overlays.getSnapshot().get('i:a')).toMatchObject({
        action,
        hidden: action === 'done' || action === 'snooze',
      });
      expect(queryClient.getQueryData(key)).toEqual(data);
      sent.resolve(ok({ changed: [], items: [{ id: 'server-only' }] }));
      await vi.waitFor(() => {
        expect(invalidate).toHaveBeenCalledTimes(1);
      });
      expect(writes.overlays.getSnapshot().has('i:a')).toBe(true);
      invalidation.resolve(undefined);
      expect(await result).toBe(true);
      expect(writes.overlays.getSnapshot().size).toBe(0);
      expect(queryClient.getQueryData(key)).toEqual(data);
      writes.dispose();
      layer.dispose();
      queryClient.clear();
    },
  );

  it('drops a failed overlay, reports the server reason and retries with the same key', async () => {
    const { layer, queryClient } = makeLayer();
    const request = vi
      .fn()
      .mockResolvedValueOnce(problem(409, 'conflict', { detail: 'Ends by itself' }))
      .mockResolvedValue(ok({ changed: [], items: [] }));
    const writes = createInboxWrites({ api: createUnavailableApi({ request }) });
    expect(
      await writes.runWrite({
        action: 'done',
        rows: rowsForTab([item('a')], 'all'),
        idempotencyKey: 'retry-key',
      }),
    ).toBe(false);
    expect(writes.overlays.getSnapshot().size).toBe(0);
    const toast = required(takeNotifications()[0]);
    expect(toast.title).toBe('Could not mark 1 done');
    expect(toast.description).toContain('Ends by itself');
    expect(toast.action?.label).toBe('Retry');
    toast.action?.onClick();
    await vi.waitFor(() => {
      expect(request).toHaveBeenCalledTimes(2);
    });
    expect(
      request.mock.calls.map((args) => (args[2] as { idempotencyKey: string }).idempotencyKey),
    ).toEqual(['retry-key', 'retry-key']);
    await vi.waitFor(() => {
      expect(writes.overlays.getSnapshot().size).toBe(0);
    });
    writes.dispose();
    layer.dispose();
    queryClient.clear();
  });

  it.each([false, true])(
    'drops overlays on generation changes and ignores a late failure=%s',
    async (failure) => {
      const { layer, queryClient } = makeLayer();
      const sent = deferred<ReturnType<typeof ok>>();
      const invalidate = vi.spyOn(layer.readEpochs, 'invalidate');
      const writes = createInboxWrites({
        api: createUnavailableApi({
          request: vi.fn(() => sent.promise) as ReturnType<typeof createUnavailableApi>['request'],
        }),
      });
      const result = writes.runWrite({
        action: 'done',
        rows: rowsForTab([item('a')], 'all'),
        idempotencyKey: 'late',
      });
      layer.generation.advance();
      expect(writes.overlays.getSnapshot().size).toBe(0);
      sent.resolve(failure ? problem(503, 'unavailable') : ok({ changed: [], items: [item('a')] }));
      await result;
      expect(invalidate).not.toHaveBeenCalled();
      expect(queryClient.getQueryCache().getAll()).toHaveLength(0);
      expect(takeNotifications()).toHaveLength(0);
      writes.dispose();
      layer.dispose();
      queryClient.clear();
    },
  );

  it('notifies overlay subscribers on a bare generation advance and cancels old queued writes', async () => {
    vi.useFakeTimers();
    const { layer, queryClient } = makeLayer();
    const gate = deferred<ReturnType<typeof ok>>();
    const request = vi.fn(() => gate.promise);
    const writes = createInboxWrites({
      api: createUnavailableApi({
        request: request as ReturnType<typeof createUnavailableApi>['request'],
      }),
    });
    const listener = vi.fn();
    const off = writes.overlays.subscribe(listener);
    const rows = rowsForTab([item('a')], 'all');
    const first = writes.runWrite({ action: 'seen', rows, idempotencyKey: 'first' });
    const queued = writes.runWrite({ action: 'done', rows, idempotencyKey: 'queued' });
    expect(listener).toHaveBeenCalledTimes(1);
    layer.generation.advance();
    await vi.advanceTimersByTimeAsync(16);
    expect(listener).toHaveBeenCalledTimes(2);
    expect(writes.overlays.getSnapshot().size).toBe(0);
    gate.resolve(ok({ changed: [], items: [] }));
    await Promise.all([first, queued]);
    expect(request).toHaveBeenCalledTimes(1);
    off();
    writes.dispose();
    layer.dispose();
    queryClient.clear();
  });

  it('refuses oversized and condition selections before sending and clears overlays when refetch fails', async () => {
    const { layer, queryClient } = makeLayer();
    const request = vi.fn().mockResolvedValue(ok({ changed: [], items: [] }));
    const writes = createInboxWrites({ api: createUnavailableApi({ request }) });
    const group = rowsForTab([item('a', { group_key: 'large', group_count: 201 })], 'all');
    expect(await writes.runWrite({ action: 'done', rows: group, idempotencyKey: 'cap' })).toBe(
      false,
    );
    expect(
      await writes.runWrite({
        action: 'done',
        rows: rowsForTab([item('b', { done_allowed: false })], 'all'),
        idempotencyKey: 'condition',
      }),
    ).toBe(false);
    expect(request).not.toHaveBeenCalled();
    vi.spyOn(layer.readEpochs, 'invalidate').mockRejectedValue(new Error('Refetch failed'));
    expect(
      await writes.runWrite({
        action: 'done',
        rows: rowsForTab([item('c')], 'all'),
        idempotencyKey: 'refetch',
      }),
    ).toBe(false);
    expect(writes.overlays.getSnapshot().size).toBe(0);
    writes.dispose();
    layer.dispose();
    queryClient.clear();
  });

  it('serializes overlapping items and group keys while disjoint writes run concurrently', async () => {
    const { layer, queryClient } = makeLayer();
    const gates = [
      deferred<ReturnType<typeof ok>>(),
      deferred<ReturnType<typeof ok>>(),
      deferred<ReturnType<typeof ok>>(),
    ];
    let n = 0;
    const request = vi.fn(() => required(gates[n++]).promise);
    const writes = createInboxWrites({
      api: createUnavailableApi({
        request: request as ReturnType<typeof createUnavailableApi>['request'],
      }),
    });
    const first = writes.runWrite({
      action: 'seen',
      rows: rowsForTab([item('a', { group_key: 'thread' })], 'snoozed'),
      idempotencyKey: 'first',
    });
    const second = writes.runWrite({
      action: 'done',
      rows: rowsForTab(
        [item('new-representative', { group_key: 'thread', group_count: 3 })],
        'all',
      ),
      idempotencyKey: 'second',
    });
    const third = writes.runWrite({
      action: 'seen',
      rows: rowsForTab([item('b')], 'all'),
      idempotencyKey: 'third',
    });
    expect(request).toHaveBeenCalledTimes(2);
    expect(
      request.mock.calls.map(
        (args) =>
          (args as unknown as [unknown, unknown, { idempotencyKey: string }])[2].idempotencyKey,
      ),
    ).toEqual(['first', 'third']);
    required(gates[0]).resolve(ok({ changed: [], items: [] }));
    await first;
    await vi.waitFor(() => {
      expect(request).toHaveBeenCalledTimes(3);
    });
    required(gates[1]).resolve(ok({ changed: [], items: [] }));
    required(gates[2]).resolve(ok({ changed: [], items: [] }));
    await Promise.all([second, third]);
    writes.dispose();
    layer.dispose();
    queryClient.clear();
  });

  it('manual unread removes queued seen and follows an in-flight seen so the item ends unread', async () => {
    vi.useFakeTimers();
    const { layer, queryClient } = makeLayer();
    let state: string = 'unread';
    const gate = deferred<ReturnType<typeof ok>>();
    const request = vi.fn(
      async (_method: unknown, _path: unknown, options: { body: BatchBody }) => {
        if (options.body.action === 'seen') {
          await gate.promise;
          state = 'seen';
        } else state = 'unread';
        return ok({ changed: [], items: [] });
      },
    );
    const rows = rowsForTab([item('a')], 'all');
    const seen = createSeenTracker({
      send: () =>
        writes.runWrite({ action: 'seen', rows, idempotencyKey: 'seen' }).then(() => undefined),
    });
    const writes = createInboxWrites({
      api: createUnavailableApi({
        request: request as ReturnType<typeof createUnavailableApi>['request'],
      }),
      seen,
    });
    seen.opened('a');
    await writes.runWrite({ action: 'unread', rows, idempotencyKey: 'unread-queued' });
    await vi.advanceTimersByTimeAsync(1000);
    expect(request).toHaveBeenCalledTimes(1);
    seen.opened('a');
    await vi.advanceTimersByTimeAsync(1000);
    const unread = writes.runWrite({ action: 'unread', rows, idempotencyKey: 'unread-inflight' });
    expect(request).toHaveBeenCalledTimes(2);
    gate.resolve(ok({ changed: [], items: [] }));
    await unread;
    expect(state).toBe('unread');
    expect(request.mock.calls.map((args) => args[2].body.action)).toEqual([
      'unread',
      'seen',
      'unread',
    ]);
    writes.dispose();
    seen.dispose();
    layer.dispose();
    queryClient.clear();
  });

  it('cancels a seen write already waiting in the item queue when unread is requested', async () => {
    const { layer, queryClient } = makeLayer();
    const gate = deferred<ReturnType<typeof ok>>();
    const request = vi
      .fn()
      .mockReturnValueOnce(gate.promise)
      .mockResolvedValue(ok({ changed: [], items: [] }));
    const writes = createInboxWrites({ api: createUnavailableApi({ request }) });
    const rows = rowsForTab([item('a')], 'all');
    const first = writes.runWrite({ action: 'seen', rows, idempotencyKey: 'first' });
    const queued = writes.runWrite({ action: 'seen', rows, idempotencyKey: 'queued' });
    const unread = writes.runWrite({ action: 'unread', rows, idempotencyKey: 'last' });
    gate.resolve(ok({ changed: [], items: [] }));
    await Promise.all([first, queued, unread]);
    expect(
      request.mock.calls.map((args) => (args[2] as { idempotencyKey: string }).idempotencyKey),
    ).toEqual(['first', 'last']);
    writes.dispose();
    layer.dispose();
    queryClient.clear();
  });
});

function undoSetup() {
  const { layer, queryClient } = makeLayer();
  const invalidate = vi.spyOn(layer.readEpochs, 'invalidate').mockResolvedValue();
  const request = vi
    .fn<ReturnType<typeof createUnavailableApi>['request']>()
    .mockResolvedValue(ok({ changed: [], items: [] }));
  const writes = createInboxWrites({
    api: createUnavailableApi({
      request: request as ReturnType<typeof createUnavailableApi>['request'],
    }),
  });
  onTestFinished(() => {
    writes.dispose();
    layer.dispose();
    queryClient.clear();
  });
  return { layer, queryClient, invalidate, request, writes };
}

describe('Inbox Undo @SHL-FR-54', () => {
  it.each([
    {
      name: 'one row',
      rows: rowsForTab([item('a')], 'all'),
      changed: ['a'],
      items: [item('a', { version: 7 })],
      title: 'Done',
      expected: [{ id: 'a', expected_version: 7 }],
    },
    {
      name: 'a selection with a stale member',
      rows: rowsForTab([item('a'), item('b'), item('already-done')], 'all'),
      changed: ['b', 'a'],
      items: [
        item('already-done', { version: 9 }),
        item('a', { version: 3 }),
        item('b', { version: 5 }),
      ],
      title: 'Marked 2 done',
      expected: [
        { id: 'b', expected_version: 5 },
        { id: 'a', expected_version: 3 },
      ],
    },
    {
      name: 'a collapsed group including members absent from the view',
      rows: rowsForTab([item('a', { group_key: 'thread', group_count: 3 })], 'all'),
      changed: ['a', 'hidden', 'snoozed'],
      items: [
        item('snoozed', { version: 6 }),
        item('a', { version: 2 }),
        item('hidden', { version: 4 }),
      ],
      title: 'Marked 3 done',
      expected: [
        { id: 'a', expected_version: 2 },
        { id: 'hidden', expected_version: 4 },
        { id: 'snoozed', expected_version: 6 },
      ],
    },
  ])(
    'offers single-shot Undo for $name using only the response changes and versions',
    async ({ rows, changed, items, title, expected }) => {
      const { writes, request, invalidate, queryClient } = undoSetup();
      request.mockResolvedValueOnce(ok({ changed, items }));
      const key = listKey('shell', 'inbox', { tab: 'all' });
      const cached = { pages: [{ items: rows.map((row) => row.item) }], pageParams: [null] };
      queryClient.setQueryData(key, cached);
      expect(await writes.runWrite({ action: 'done', rows, idempotencyKey: 'forward' })).toBe(true);
      const [toast] = takeNotifications();
      expect(toast).toMatchObject({ key: 'inbox.undo', title, action: { label: 'Undo' } });
      required(toast?.action).onClick();
      required(toast?.action).onClick();
      await vi.waitFor(() => {
        expect(request).toHaveBeenCalledTimes(2);
        expect(invalidate).toHaveBeenCalledTimes(2);
      });
      const inverse = required(request.mock.calls[1]);
      expect(inverse.slice(0, 2)).toEqual(['POST', '/api/v1/inbox/items:batchUpdate']);
      expect(inverse[2]?.body).toEqual({ action: 'reopen', items: expected });
      expect(inverse[2]?.idempotencyKey).toBeTypeOf('string');
      expect(request.mock.calls[1]?.[2]?.idempotencyKey).not.toBe('forward');
      expect(writes.overlays.getSnapshot().size).toBe(0);
      expect(queryClient.getQueryData(key)).toEqual(cached);
      expect(takeNotifications()).toEqual([]);
    },
  );

  it('keys consecutive done toasts alike and only the latest Undo can restore items', async () => {
    const { writes, request, invalidate } = undoSetup();
    request
      .mockResolvedValueOnce(ok({ changed: ['a'], items: [item('a', { version: 2 })] }))
      .mockResolvedValueOnce(ok({ changed: ['b'], items: [item('b', { version: 4 })] }));
    await writes.runWrite({
      action: 'done',
      rows: rowsForTab([item('a')], 'all'),
      idempotencyKey: 'first',
    });
    const first = required(takeNotifications()[0]);
    await writes.runWrite({
      action: 'done',
      rows: rowsForTab([item('b')], 'all'),
      idempotencyKey: 'second',
    });
    const second = required(takeNotifications()[0]);
    expect(first.key).toBe('inbox.undo');
    expect(second.key).toBe(first.key);
    required(first.action).onClick();
    expect(request).toHaveBeenCalledTimes(2);
    required(second.action).onClick();
    await vi.waitFor(() => {
      expect(invalidate).toHaveBeenCalledTimes(3);
    });
    expect(request.mock.calls[2]?.[2]?.body).toEqual({
      action: 'reopen',
      items: [{ id: 'b', expected_version: 4 }],
    });
  });

  it.each([1, 3])(
    'keeps the forward wording without Undo when changed is empty (count=%s)',
    async (count) => {
      const { writes, request } = undoSetup();
      request.mockResolvedValueOnce(ok({ changed: [], items: [item('a', { version: 9 })] }));
      await writes.runWrite({
        action: 'done',
        rows: rowsForTab([item('a', { group_key: 'thread', group_count: count })], 'all'),
        idempotencyKey: 'noop',
      });
      expect(takeNotifications()).toEqual([
        { key: 'inbox.undo', title: count === 1 ? 'Done' : 'Marked 3 done' },
      ]);
      expect(request).toHaveBeenCalledTimes(1);
    },
  );

  it.each(['seen', 'unread'] as const)('offers no success or Undo toast for %s', async (action) => {
    const { writes } = undoSetup();
    await writes.runWrite({ action, rows: rowsForTab([item('a')], 'all'), idempotencyKey: 'read' });
    expect(takeNotifications()).toEqual([]);
  });

  it('keeps only the failure toast after a failed forward write', async () => {
    const { writes, request } = undoSetup();
    request.mockResolvedValueOnce(problem(503, 'service_unavailable'));
    expect(
      await writes.runWrite({
        action: 'done',
        rows: rowsForTab([item('a')], 'all'),
        idempotencyKey: 'failed',
      }),
    ).toBe(false);
    const toasts = takeNotifications();
    expect(toasts).toHaveLength(1);
    expect(toasts[0]).toMatchObject({ title: 'Could not mark 1 done', action: { label: 'Retry' } });
    expect(toasts[0]?.action?.onClick).toBeTypeOf('function');
  });

  it('queues Undo after a pending member write and before later group writes without an overlay', async () => {
    const { writes, request, invalidate } = undoSetup();
    const pending = deferred<ReturnType<typeof ok>>();
    const restoring = deferred<ReturnType<typeof ok>>();
    request.mockResolvedValueOnce(
      ok({
        changed: ['a', 'hidden'],
        items: [item('a', { version: 2 }), item('hidden', { version: 8 })],
      }),
    );
    await writes.runWrite({
      action: 'done',
      rows: rowsForTab([item('a', { group_key: 'thread', group_count: 2 })], 'all'),
      idempotencyKey: 'done',
    });
    const undo = required(takeNotifications()[0]?.action);
    request.mockReturnValueOnce(pending.promise).mockReturnValueOnce(restoring.promise);
    const member = writes.runWrite({
      action: 'seen',
      rows: rowsForTab([item('hidden')], 'done'),
      idempotencyKey: 'pending-member',
    });
    undo.onClick();
    const later = writes.runWrite({
      action: 'seen',
      rows: rowsForTab(
        [item('different-representative', { group_key: 'thread', group_count: 2 })],
        'all',
      ),
      idempotencyKey: 'later-group',
    });
    expect(request).toHaveBeenCalledTimes(2);
    pending.resolve(ok({ changed: [], items: [] }));
    await member;
    await vi.waitFor(() => {
      expect(request).toHaveBeenCalledTimes(3);
    });
    expect(request.mock.calls[2]?.[2]?.body).toEqual({
      action: 'reopen',
      items: [
        { id: 'a', expected_version: 2 },
        { id: 'hidden', expected_version: 8 },
      ],
    });
    expect(writes.overlays.getSnapshot().size).toBe(0);
    restoring.resolve(ok({ changed: ['a', 'hidden'], items: [] }));
    await later;
    expect(request.mock.calls.map((args) => (args[2]?.body as BatchBody).action)).toEqual([
      'done',
      'seen',
      'reopen',
      'seen',
    ]);
    expect(invalidate).toHaveBeenCalledTimes(4);
  });

  it.each([1, 2])(
    'reports a version conflict and invalidates the whole Inbox (count=%s)',
    async (count) => {
      const { writes, request, invalidate } = undoSetup();
      const items = Array.from({ length: count }, (_, index) =>
        item(String(index), { version: 2 }),
      );
      request
        .mockResolvedValueOnce(ok({ changed: items.map((item) => item.id), items }))
        .mockResolvedValueOnce(problem(412, 'version_conflict'));
      await writes.runWrite({
        action: 'done',
        rows: rowsForTab(items, 'all'),
        idempotencyKey: 'done',
      });
      required(takeNotifications()[0]?.action).onClick();
      await vi.waitFor(() => {
        expect(invalidate).toHaveBeenCalledTimes(2);
      });
      expect(takeNotifications()).toEqual([
        { title: `Couldn't undo: ${count === 1 ? 'it' : 'they'} changed in the meantime` },
      ]);
    },
  );

  it('shows the problem detail without Retry for a 409', async () => {
    const { writes, request } = undoSetup();
    request
      .mockResolvedValueOnce(ok({ changed: ['a'], items: [item('a', { version: 2 })] }))
      .mockResolvedValueOnce(
        problem(409, 'conflict', { detail: 'A newer item replaced this one' }),
      );
    await writes.runWrite({
      action: 'done',
      rows: rowsForTab([item('a')], 'all'),
      idempotencyKey: 'done',
    });
    required(takeNotifications()[0]?.action).onClick();
    await vi.waitFor(() => {
      expect(request).toHaveBeenCalledTimes(2);
    });
    expect(await vi.waitFor(() => required(takeNotifications()[0]))).toEqual({
      title: "Couldn't undo",
      description: 'A newer item replaced this one',
    });
  });

  it.each(['network', '5xx'])(
    'retries a failed inverse with the same key after a %s failure',
    async (failure) => {
      const { writes, request, invalidate } = undoSetup();
      request.mockResolvedValueOnce(ok({ changed: ['a'], items: [item('a', { version: 2 })] }));
      if (failure === 'network') request.mockRejectedValueOnce(new TypeError('Failed to fetch'));
      else request.mockResolvedValueOnce(problem(503, 'service_unavailable'));
      await writes.runWrite({
        action: 'done',
        rows: rowsForTab([item('a')], 'all'),
        idempotencyKey: 'done',
      });
      required(takeNotifications()[0]?.action).onClick();
      await vi.waitFor(() => {
        expect(request).toHaveBeenCalledTimes(2);
      });
      const retry = await vi.waitFor(() => required(takeNotifications()[0]));
      expect(retry).toMatchObject({ title: "Couldn't undo", action: { label: 'Retry' } });
      required(retry.action).onClick();
      await vi.waitFor(() => {
        expect(request).toHaveBeenCalledTimes(3);
        expect(invalidate).toHaveBeenCalledTimes(2);
      });
      expect(request.mock.calls[2]).toEqual(request.mock.calls[1]);
    },
  );

  it.each(['generation', 'sign-out'])('ignores Undo after a %s change', async (change) => {
    const { writes, request, layer } = undoSetup();
    request.mockResolvedValueOnce(ok({ changed: ['a'], items: [item('a', { version: 2 })] }));
    await writes.runWrite({
      action: 'done',
      rows: rowsForTab([item('a')], 'all'),
      idempotencyKey: 'done',
    });
    const undo = required(takeNotifications()[0]?.action);
    if (change === 'generation') layer.generation.advance();
    else writes.dispose();
    undo.onClick();
    await Promise.resolve();
    expect(request).toHaveBeenCalledTimes(1);
    expect(takeNotifications()).toEqual([]);
  });

  it('ignores Retry after access changes', async () => {
    const { writes, request, layer } = undoSetup();
    request
      .mockResolvedValueOnce(ok({ changed: ['a'], items: [item('a', { version: 2 })] }))
      .mockRejectedValueOnce(new TypeError('Failed to fetch'));
    await writes.runWrite({
      action: 'done',
      rows: rowsForTab([item('a')], 'all'),
      idempotencyKey: 'done',
    });
    required(takeNotifications()[0]?.action).onClick();
    await vi.waitFor(() => {
      expect(request).toHaveBeenCalledTimes(2);
    });
    const retry = await vi.waitFor(() => required(takeNotifications()[0]?.action));
    layer.generation.advance();
    retry.onClick();
    await Promise.resolve();
    expect(request).toHaveBeenCalledTimes(2);
  });

  it('checks the write guard again on Undo', async () => {
    const { writes, request } = undoSetup();
    request.mockResolvedValueOnce(ok({ changed: ['a'], items: [item('a', { version: 2 })] }));
    await writes.runWrite({
      action: 'done',
      rows: rowsForTab([item('a')], 'all'),
      idempotencyKey: 'done',
    });
    const undo = required(takeNotifications()[0]?.action);
    onlineManager.setOnline(false);
    undo.onClick();
    await vi.waitFor(() => {
      expect(takeNotifications()).toEqual([{ title: "Couldn't undo", description: 'Offline' }]);
    });
    expect(request).toHaveBeenCalledTimes(1);
  });

  it.each([1, 3])(
    'formats the snooze toast like the menu in the profile zone and offers unsnooze (count=%s)',
    async (count) => {
      const { writes, request } = undoSetup();
      const preset = required(
        snoozePresets(new Date('2026-10-25T23:30:00Z'), 'Asia/Tokyo', [1, 2, 3, 4, 5])[1],
      );
      expect(preset.display).toContain('09:00');
      const items = Array.from({ length: count }, (_, index) =>
        item(String(index), { version: index + 2 }),
      );
      request.mockResolvedValueOnce(ok({ changed: items.map((item) => item.id), items }));
      await writes.runWrite({
        action: 'snooze',
        rows: rowsForTab(items, 'all'),
        until: preset.until,
        timeZone: 'Asia/Tokyo',
        idempotencyKey: 'snooze',
      });
      const toast = required(takeNotifications()[0]);
      expect(toast.title).toBe(`Snoozed${count === 1 ? '' : ' 3'} until ${preset.display}`);
      required(toast.action).onClick();
      await vi.waitFor(() => {
        expect(request).toHaveBeenCalledTimes(2);
      });
      expect(request.mock.calls[1]?.[2]?.body).toEqual({
        action: 'unsnooze',
        items: items.map((item) => ({ id: item.id, expected_version: item.version })),
      });
    },
  );
});

function required<T>(value: T | undefined | null): T {
  if (value == null) throw new Error('Expected a value');
  return value;
}
