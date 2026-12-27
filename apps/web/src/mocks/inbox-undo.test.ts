import type { Paths } from '@wrapt/api-client/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { mockInbox, raiseMockItem, resetMockInbox } from './inbox';
import * as inbox from './inbox';
import * as realtime from './realtime';
import { endMockSession, startMockSession } from './state';
import { maya, mockServer, request, tom } from './test-helpers';

type Page = Paths['/api/v1/inbox/items']['get']['responses'][200]['content']['application/json'];
type Item = Page['items'][number];
type Result =
  Paths['/api/v1/inbox/items:batchUpdate']['post']['responses'][200]['content']['application/json'];

mockServer(resetMockInbox);
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date('2026-10-25T09:00:00Z'));
  mockInbox.items.set(maya, new Map());
});
afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

const batch = (body: unknown, key?: string) =>
  request('inbox/items:batchUpdate', 'POST', body, key ? { 'Idempotency-Key': key } : {});
const act = (id: string, action: string, body?: unknown, headers?: Record<string, string>) =>
  request(`inbox/items/${id}:${action}`, 'POST', body, headers);
const inverse = (id: string, action: string, version: number, key?: string) =>
  act(id, action, undefined, {
    'If-Match': `"${String(version)}"`,
    ...(key ? { 'Idempotency-Key': key } : {}),
  });
const expected = (id: string, expected_version: number) => ({ id, expected_version });
const inHours = (hours: number) => new Date(Date.now() + hours * 3600_000).toISOString();
const stored = (id: string) => {
  const item = mockInbox.items.get(maya)?.get(id);
  if (!item) throw new Error(`Missing Inbox item ${id}`);
  return item;
};
const counts = async (): Promise<unknown> => (await request('inbox/counts')).json();
async function result(response: Response): Promise<Result> {
  expect(response.status).toBe(200);
  return response.json() as Promise<Result>;
}
async function item(response: Response, version: number): Promise<Item> {
  expect(response.status).toBe(200);
  expect(response.headers.get('ETag')).toBe(`"${String(version)}"`);
  const body = (await response.json()) as Item;
  expect(body.version).toBe(version);
  for (const field of ['prior_state', 'prior_snoozed_until', 'prior_seen_at', 'dedupe_key'])
    expect(body).not.toHaveProperty(field);
  return body;
}
async function problem(response: Response, status: number, code: string) {
  expect(response.status).toBe(status);
  const body: unknown = await response.json();
  expect(body).toMatchObject({ status, code });
  return body;
}
function cleared(id: string) {
  expect(stored(id)).toMatchObject({
    prior_state: null,
    prior_snoozed_until: null,
    prior_seen_at: null,
  });
}

describe('Inbox Undo mock mirrors inbox_undo.rs @SHL-FR-54', () => {
  it('new_item_done_and_read_tracking_keep_lifecycle_history', async () => {
    const { id } = raiseMockItem(maya);
    expect(stored(id).version).toBe(1);
    cleared(id);
    const page = (await (await request('inbox/items')).json()) as Page;
    expect(page.items[0]?.version).toBe(1);
    expect(page.items[0]).not.toHaveProperty('prior_state');
    expect(await result(await batch({ ids: [id], action: 'seen' }))).toMatchObject({
      changed: [],
      items: [{ version: 1 }],
    });
    await item(await act(id, 'unread'), 1);
    await item(await act(id, 'done'), 2);
    expect(stored(id)).toMatchObject({
      prior_state: 'open',
      prior_snoozed_until: null,
      prior_seen_at: null,
      seen_at: inHours(0),
    });
    const before = structuredClone(stored(id));
    const notify = vi.spyOn(realtime, 'emitNotify');
    vi.setSystemTime(new Date(inHours(1)));
    await item(await act(id, 'done'), 2);
    expect(stored(id)).toEqual(before);
    expect(notify).not.toHaveBeenCalled();
  });

  it('snooze_records_prior_state_and_identical_snooze_is_a_noop', async () => {
    const { id } = raiseMockItem(maya);
    const first = inHours(2);
    await item(await act(id, 'snooze', { until: first }), 2);
    const before = structuredClone(stored(id));
    expect(before).toMatchObject({ prior_state: 'open', prior_seen_at: null });
    await act(id, 'unread');
    const unread = structuredClone(stored(id));
    const notify = vi.spyOn(realtime, 'emitNotify');
    vi.setSystemTime(new Date(inHours(0.5)));
    // Different RFC3339 spelling still denotes the identical instant.
    await item(await act(id, 'snooze', { until: '2026-10-25T12:00:00+01:00' }), 2);
    expect(stored(id)).toEqual(unread);
    expect(notify).not.toHaveBeenCalled();
    await item(await act(id, 'snooze', { until: inHours(4) }), 3);
    expect(stored(id)).toMatchObject({
      prior_state: 'snoozed',
      prior_snoozed_until: first,
      prior_seen_at: null,
    });
    const later = structuredClone(stored(id));
    await item(await act(id, 'done'), 4);
    expect(stored(id)).toMatchObject({
      prior_state: 'snoozed',
      prior_snoozed_until: later.snoozed_until,
      prior_seen_at: later.seen_at,
    });
  });

  it('dedupe_content_updates_keep_the_lifecycle_version', async () => {
    const { id } = raiseMockItem(maya, { dedupe_key: 'sample' });
    await act(id, 'snooze', { until: inHours(2) });
    const before = structuredClone(stored(id));
    const updated = raiseMockItem(maya, {
      dedupe_key: 'sample',
      title: 'Updated sample',
      body_md: 'New body',
      due_at: inHours(1),
    });
    expect(updated.id).toBe(id);
    expect(stored(id)).toEqual({
      ...before,
      title: 'Updated sample',
      body_md: 'New body',
      due_at: inHours(1),
    });
  });

  it('resolve_by_key_and_subject_increment_version_and_clear_history', async () => {
    const byKey = raiseMockItem(maya, { dedupe_key: 'resolved-key' });
    const bySubject = raiseMockItem(maya, { subject_ref: 'T-1', lifecycle: 'condition' });
    for (const { id } of [byKey, bySubject]) {
      await act(id, 'snooze', { until: inHours(2) });
      const seen = stored(id).seen_at;
      expect(inbox.resolveMockItem(stored(id), 'condition_cleared')).toBe(true);
      expect(stored(id)).toMatchObject({
        state: 'resolved',
        version: 3,
        snoozed_until: null,
        seen_at: seen,
      });
      cleared(id);
      const before = structuredClone(stored(id));
      expect(inbox.resolveMockItem(stored(id), 'condition_cleared')).toBe(false);
      expect(stored(id)).toEqual(before);
    }
  });

  it('review_resolution_increments_version_and_clears_lifecycle_history', async () => {
    const { resetMockReview } = await import('./review');
    resetMockReview();
    const target = [...(mockInbox.items.get(maya)?.values() ?? [])].find(
      (entry) => entry.source_ref === 'PC-1' && entry.type_id === 'review.request',
    );
    const id = required(target).id;
    await item(await act(id, 'snooze', { until: inHours(2) }), 2);
    expect(stored(id)).toMatchObject({ prior_state: 'open' });
    const response = await request(
      'review/proposals/PC-1:reject',
      'POST',
      { reason_code: 'wrong' },
      { 'If-Match': '"1"' },
    );
    expect(response.status).toBe(200);
    expect(stored(id)).toMatchObject({ state: 'resolved', version: 3, snoozed_until: null });
    cleared(id);
    await problem(await inverse(id, 'unsnooze', 2), 412, 'version_conflict');
  });

  it('an_event_item_reopens_when_its_time_comes', async () => {
    const { id } = raiseMockItem(maya);
    await act(id, 'snooze', { until: inHours(2) });
    const before = structuredClone(stored(id));
    await inbox.runMockUnsnooze();
    expect(stored(id)).toEqual(before);
    vi.setSystemTime(new Date(inHours(3)));
    const notify = vi.spyOn(realtime, 'emitNotify');
    await inbox.runMockUnsnooze();
    expect(stored(id)).toMatchObject({
      state: 'open',
      snoozed_until: null,
      seen_at: null,
      version: 3,
    });
    cleared(id);
    expect(notify.mock.calls).toEqual([['user:me', { kind: 'inbox.item.reopened' }]]);
    await problem(await inverse(id, 'unsnooze', 2), 412, 'version_conflict');
  });

  it.each([false, true])(
    'a_condition_item_asks_its_check_under_the_recipients_context: %s',
    async (stillTrue) => {
      const { id } = raiseMockItem(maya, { lifecycle: 'condition', done_allowed: false });
      await act(id, 'snooze', { until: inHours(2) });
      vi.setSystemTime(new Date(inHours(3)));
      const check = vi.fn(() => stillTrue);
      const notify = vi.spyOn(realtime, 'emitNotify');
      await inbox.runMockUnsnooze(check);
      expect(check).toHaveBeenCalledWith(expect.objectContaining({ id }), maya);
      expect(stored(id)).toMatchObject({ state: stillTrue ? 'open' : 'resolved', version: 3 });
      cleared(id);
      expect(notify.mock.calls).toEqual([
        ['user:me', { kind: stillTrue ? 'inbox.item.reopened' : 'inbox.item.resolved' }],
      ]);
    },
  );

  it('a_newer_snooze_made_while_the_check_runs_survives_a_false_answer', async () => {
    const { id } = raiseMockItem(maya, { lifecycle: 'condition', done_allowed: false });
    await act(id, 'snooze', { until: inHours(2) });
    vi.setSystemTime(new Date(inHours(3)));
    const later = inHours(4);
    await inbox.runMockUnsnooze(async () => {
      await act(id, 'snooze', { until: later });
      return false;
    });
    expect(stored(id)).toMatchObject({
      state: 'snoozed',
      snoozed_until: later,
      version: 3,
      prior_state: 'snoozed',
    });
  });

  it('reopen_restores_unread_and_counts_and_emits_recipient_event', async () => {
    const { id } = raiseMockItem(maya);
    const initial = await counts();
    await act(id, 'done');
    expect(await counts()).toMatchObject({ unread: 0 });
    await item(await act(id, 'unread'), 2);
    await batch({ ids: [id], action: 'seen' });
    const notify = vi.spyOn(realtime, 'emitNotify');
    expect(await item(await inverse(id, 'reopen', 2), 3)).toMatchObject({
      state: 'open',
      seen_at: null,
    });
    expect(await counts()).toEqual(initial);
    cleared(id);
    expect(notify.mock.calls).toEqual([['user:me', { kind: 'inbox.item.reopened' }]]);
  });

  it('unsnooze_restores_read_state_and_unread_count', async () => {
    const { id } = raiseMockItem(maya);
    await act(id, 'snooze', { until: inHours(2) });
    expect(await counts()).toMatchObject({ unread: 0 });
    expect(await item(await inverse(id, 'unsnooze', 2), 3)).toMatchObject({ seen_at: null });
    expect(await counts()).toMatchObject({ unread: 1 });
    await batch({ ids: [id], action: 'seen' });
    const seen = stored(id).seen_at;
    await act(id, 'snooze', { until: inHours(2) });
    await act(id, 'unread');
    expect(await item(await inverse(id, 'unsnooze', 4), 5)).toMatchObject({ seen_at: seen });
    expect(await counts()).toMatchObject({ unread: 0 });
    cleared(id);
  });

  it.each(['reopen', 'unsnooze'] as const)(
    '%s_restores_future_snooze_or_opens_after_it_expires',
    async (action) => {
      for (const expired of [false, true]) {
        const { id } = raiseMockItem(maya);
        const until = inHours(2);
        await act(id, 'snooze', { until });
        const seen = stored(id).seen_at;
        await act(id, action === 'reopen' ? 'done' : 'snooze', { until: inHours(4) });
        if (expired) vi.setSystemTime(new Date(inHours(3)));
        const notify = vi.spyOn(realtime, 'emitNotify').mockClear();
        expect(await item(await inverse(id, action, 3), 4)).toMatchObject({
          state: expired ? 'open' : 'snoozed',
          snoozed_until: expired ? null : until,
          seen_at: seen,
        });
        cleared(id);
        expect(notify.mock.calls).toEqual([
          ['user:me', { kind: expired ? 'inbox.item.reopened' : 'inbox.item.snoozed' }],
        ]);
      }
    },
  );

  it.each([
    ['done', 'reopen', '2026-10-24T12:00:00Z'],
    ['snoozed', 'unsnooze', null],
  ] as const)(
    'legacy_restore_without_history_keeps_read_state: %s',
    async (state, action, seen) => {
      const { id } = raiseMockItem(maya);
      Object.assign(stored(id), {
        state,
        seen_at: seen,
        snoozed_until: state === 'snoozed' ? inHours(2) : null,
      });
      expect(await item(await inverse(id, action, 1), 2)).toMatchObject({
        state: 'open',
        seen_at: seen,
      });
      cleared(id);
    },
  );

  it('inverse_preconditions_precede_state_and_noops_emit_nothing', async () => {
    const { id } = raiseMockItem(maya);
    const before = structuredClone(stored(id));
    const notify = vi.spyOn(realtime, 'emitNotify');
    for (const action of ['reopen', 'unsnooze']) {
      await item(await inverse(id, action, 1), 1);
      expect(await result(await batch({ action, items: [expected(id, 1)] }))).toMatchObject({
        changed: [],
      });
      await problem(await inverse(id, action, 99), 412, 'version_conflict');
    }
    expect(stored(id)).toEqual(before);
    expect(notify).not.toHaveBeenCalled();
    for (const [state, action] of [
      ['snoozed', 'reopen'],
      ['done', 'unsnooze'],
      ['resolved', 'reopen'],
      ['resolved', 'unsnooze'],
    ] as const) {
      stored(id).state = state;
      await problem(await inverse(id, action, 99), 412, 'version_conflict');
      await problem(await inverse(id, action, 1), 409, 'conflict');
    }
    expect(notify).not.toHaveBeenCalled();
  });

  it.each(['reopen', 'unsnooze'])(
    'inverse_requires_if_match_and_conflicts_show_current_with_no_write: %s',
    async (action) => {
      const { id } = raiseMockItem(maya);
      for (const header of [undefined, '*']) {
        await problem(
          await act(id, action, { expected_version: 1 }, header ? { 'If-Match': header } : {}),
          428,
          'precondition_required',
        );
      }
      for (const header of ['W/"1"', '1', '"1", "2"']) {
        await problem(
          await act(id, action, undefined, { 'If-Match': header }),
          400,
          'malformed_request',
        );
      }
      const current = await item(
        await act(id, action === 'reopen' ? 'done' : 'snooze', { until: inHours(2) }),
        2,
      );
      const before = structuredClone(stored(id));
      const notify = vi.spyOn(realtime, 'emitNotify');
      expect(await problem(await inverse(id, action, 1), 412, 'version_conflict')).toMatchObject({
        current_version: 2,
        current,
      });
      expect(stored(id)).toEqual(before);
      expect(notify).not.toHaveBeenCalled();
      await item(await inverse(id, action, 2), 3);
    },
  );

  it.each(['reopen', 'unsnooze'])(
    'inverse_batches_validate_field_presence_size_and_distinct_ids: %s',
    async (action) => {
      const { id } = raiseMockItem(maya);
      const before = structuredClone(stored(id));
      const invalid = [
        { body: { action }, pointer: '/items', code: 'required' },
        { body: { action, items: [] }, pointer: '/items', code: 'length' },
        {
          body: { action, items: [expected(id, 1), expected(id, 1)] },
          pointer: '/items/1/id',
          code: 'duplicate',
        },
        {
          body: {
            action,
            items: Array.from({ length: 201 }, () => expected(crypto.randomUUID(), 1)),
          },
          pointer: '/items',
          code: 'length',
        },
        ...['ids', 'group_keys', 'until'].flatMap((field) =>
          (field === 'until' ? [inHours(2), null] : [[id], []]).map((value) => ({
            body: { action, items: [expected(id, 1)], [field]: value },
            pointer: `/${field}`,
            code: 'forbidden',
          })),
        ),
      ];
      for (const { body, pointer, code } of invalid) {
        expect(await problem(await batch(body), 422, 'validation_failed')).toMatchObject({
          errors: expect.arrayContaining([
            { pointer, code, message: expect.any(String) as unknown },
          ]) as unknown,
        });
      }
      expect(stored(id)).toEqual(before);
    },
  );

  it.each(['done', 'snooze', 'seen', 'unread'])(
    'forward actions forbid even empty items: %s',
    async (action) => {
      const { id } = raiseMockItem(maya);
      for (const items of [[], [expected(id, 1)]]) {
        expect(
          await problem(
            await batch({ action, ids: [id], items, until: inHours(2) }),
            422,
            'validation_failed',
          ),
        ).toMatchObject({
          errors: [
            {
              pointer: '/items',
              code: 'forbidden',
              message: 'items is only allowed for inverse actions',
            },
          ],
        });
      }
      expect(stored(id).version).toBe(1);
    },
  );

  it('sent arrays are non-null and inverse entries need integer versions and ids', async () => {
    const { id } = raiseMockItem(maya);
    for (const field of ['ids', 'group_keys', 'items'])
      await problem(
        await batch({ action: 'done', ids: [id], [field]: null }),
        422,
        'validation_failed',
      );
    for (const target of [
      { id },
      { expected_version: 1 },
      expected(id, 1.5),
      expected(id, '1' as unknown as number),
      expected(id, null as unknown as number),
    ])
      await problem(await batch({ action: 'reopen', items: [target] }), 422, 'validation_failed');
  });

  it('batch_versions_are_checked_together_before_any_state_or_write', async () => {
    const ids = Array.from({ length: 3 }, () => raiseMockItem(maya).id);
    await batch({ ids, action: 'done' });
    const before = structuredClone(mockInbox.items.get(maya));
    const notify = vi.spyOn(realtime, 'emitNotify');
    const targets = [
      expected(required(ids[2]), 1),
      expected(required(ids[0]), 2),
      expected(required(ids[1]), 99),
    ];
    expect(
      await problem(await batch({ action: 'reopen', items: targets }), 412, 'version_conflict'),
    ).toMatchObject({
      errors: [
        {
          pointer: '/items/0/expected_version',
          code: 'version_conflict',
          message: "the item's lifecycle version has changed",
        },
        {
          pointer: '/items/2/expected_version',
          code: 'version_conflict',
          message: "the item's lifecycle version has changed",
        },
      ],
    });
    expect(mockInbox.items.get(maya)).toEqual(before);
    expect(notify).not.toHaveBeenCalled();
    const success = await result(
      await batch({ action: 'reopen', items: ids.map((id) => expected(id, 2)) }),
    );
    expect(success.changed.toSorted()).toEqual(ids.toSorted());
    expect(success.items.every((item) => item.version === 3 && item.state === 'open')).toBe(true);
    expect(
      (await result(await batch({ action: 'reopen', items: ids.map((id) => expected(id, 3)) })))
        .changed,
    ).toEqual([]);
  });

  it('inverse batches accept 200 distinct items', async () => {
    const items = Array.from({ length: 200 }, () => expected(raiseMockItem(maya).id, 1));
    expect(await result(await batch({ action: 'unsnooze', items }))).toMatchObject({ changed: [] });
  });

  it('batch_state_conflicts_restore_nothing_and_versions_win_over_state', async () => {
    const a = raiseMockItem(maya).id,
      b = raiseMockItem(maya).id;
    await act(a, 'done');
    await act(b, 'snooze', { until: inHours(2) });
    const before = structuredClone(mockInbox.items.get(maya));
    const notify = vi.spyOn(realtime, 'emitNotify');
    await problem(
      await batch({ action: 'reopen', items: [expected(a, 1), expected(b, 2)] }),
      412,
      'version_conflict',
    );
    await problem(
      await batch({ action: 'reopen', items: [expected(a, 2), expected(b, 2)] }),
      409,
      'conflict',
    );
    await problem(
      await batch({ action: 'unsnooze', items: [expected(b, 2), expected(a, 2)] }),
      409,
      'conflict',
    );
    expect(mockInbox.items.get(maya)).toEqual(before);
    expect(notify).not.toHaveBeenCalled();
  });

  it('newer_dedupe_holder_refuses_single_and_atomic_batch_reopen', async () => {
    const a = raiseMockItem(maya, { dedupe_key: 'a' }).id,
      b = raiseMockItem(maya, { dedupe_key: 'b' }).id;
    await batch({ action: 'done', ids: [a, b] });
    const replacement = raiseMockItem(maya, { dedupe_key: 'b' });
    for (const state of ['open', 'snoozed']) {
      if (state === 'snoozed') await act(replacement.id, 'snooze', { until: inHours(2) });
      const before = structuredClone(mockInbox.items.get(maya));
      const notify = vi.spyOn(realtime, 'emitNotify').mockClear();
      await problem(await inverse(b, 'reopen', 2), 409, 'conflict');
      await problem(
        await batch({ action: 'reopen', items: [expected(a, 2), expected(b, 2)] }),
        409,
        'conflict',
      );
      expect(mockInbox.items.get(maya)).toEqual(before);
      expect(notify).not.toHaveBeenCalled();
    }
  });

  it('a_batch_cannot_restore_two_done_items_with_the_same_dedupe_key', async () => {
    const first = raiseMockItem(maya, { dedupe_key: 'same' }).id;
    await act(first, 'done');
    const second = raiseMockItem(maya, { dedupe_key: 'same' }).id;
    await act(second, 'done');
    const before = structuredClone(mockInbox.items.get(maya));
    const notify = vi.spyOn(realtime, 'emitNotify');
    await problem(
      await batch({ action: 'reopen', items: [expected(first, 2), expected(second, 2)] }),
      409,
      'conflict',
    );
    expect(mockInbox.items.get(maya)).toEqual(before);
    expect(notify).not.toHaveBeenCalled();
  });

  it.each([false, true])(
    'concurrent_insertion_refuses_restore_and_rolls_back_every_batch_restore_and_event: batch=%s',
    async (isBatch) => {
      const a = raiseMockItem(maya, { dedupe_key: 'a' }).id,
        b = raiseMockItem(maya, { dedupe_key: 'b' }).id;
      await batch({ action: 'done', ids: [a, b] });
      let release: () => void = () => undefined;
      mockInbox.holdWrites = new Promise<void>((resolve) => {
        release = resolve;
      });
      const restoring = isBatch
        ? batch({ action: 'reopen', items: [expected(a, 2), expected(b, 2)] })
        : inverse(b, 'reopen', 2);
      try {
        await vi.waitFor(() => {
          expect(mockInbox.requests).toHaveLength(2);
        });
        raiseMockItem(maya, { dedupe_key: 'b' });
      } finally {
        mockInbox.holdWrites = undefined;
        release();
      }
      const before = structuredClone(mockInbox.items.get(maya));
      const notify = vi.spyOn(realtime, 'emitNotify');
      await problem(await restoring, 409, 'conflict');
      expect(mockInbox.items.get(maya)).toEqual(before);
      expect(notify).not.toHaveBeenCalled();
    },
  );

  it('batch_changed_tracks_only_actual_lifecycle_changes_and_group_members', async () => {
    const ids = Array.from(
      { length: 2 },
      () => raiseMockItem(maya, { group_key: 'tasks:team' }).id,
    );
    const done = await result(await batch({ group_keys: ['tasks:team'], action: 'done' }));
    expect(done.changed.toSorted()).toEqual(ids.toSorted());
    expect(done.items.every((item) => item.version === 2)).toBe(true);
    expect((await result(await batch({ ids, action: 'done' }))).changed).toEqual([]);
    const { id } = raiseMockItem(maya);
    const snooze = (until: string) => batch({ ids: [id], action: 'snooze', until });
    expect((await result(await snooze(inHours(2)))).changed).toEqual([id]);
    expect((await result(await snooze(inHours(2)))).changed).toEqual([]);
    expect((await result(await snooze(inHours(3)))).changed).toEqual([id]);
    for (const action of ['seen', 'unread'])
      expect((await result(await batch({ ids: [id], action }))).changed).toEqual([]);
    expect(
      await result(await batch({ action: 'unsnooze', items: [expected(id, 3)] })),
    ).toMatchObject({ changed: [id], items: [{ version: 4 }] });
  });

  it('idempotent_replays_store_etags_changed_and_one_restore_event', async () => {
    const { id } = raiseMockItem(maya);
    const body = { ids: [id], action: 'done' };
    const first = await result(await batch(body, 'done-key'));
    expect(first.changed).toEqual([id]);
    expect(await result(await batch(body, 'done-key'))).toEqual(first);
    const restored = await item(await inverse(id, 'reopen', 2, 'reopen-key'), 3);
    const notify = vi.spyOn(realtime, 'emitNotify');
    expect(await item(await inverse(id, 'reopen', 2, 'reopen-key'), 3)).toEqual(restored);
    expect(notify).not.toHaveBeenCalled();
    await act(id, 'snooze', { until: inHours(2) });
    const undo = { action: 'unsnooze', items: [expected(id, 4)] };
    const unsnoozed = await result(await batch(undo, 'unsnooze-key'));
    expect(unsnoozed.changed).toEqual([id]);
    await act(id, 'done');
    notify.mockClear();
    expect(await result(await batch(undo, 'unsnooze-key'))).toEqual(unsnoozed);
    expect(stored(id)).toMatchObject({ state: 'done', version: 6 });
    expect(notify).not.toHaveBeenCalled();
  });

  it('inverse_authorization_uses_recipient_read_rule_and_scope', async () => {
    const { id } = raiseMockItem(maya);
    await act(id, 'done');
    startMockSession(tom);
    expect(await problem(await inverse(id, 'reopen', 1), 404, 'not_found')).not.toHaveProperty(
      'current',
    );
    const allowed = raiseMockItem(tom, { subject_ref: 'T-1' }).id;
    const restricted = raiseMockItem(tom, { subject_ref: 'C-41' }).id;
    for (const target of [allowed, restricted]) await act(target, 'done');
    const response = await problem(
      await batch({ action: 'reopen', items: [expected(allowed, 1), expected(restricted, 1)] }),
      404,
      'not_found',
    );
    expect(response).not.toHaveProperty('current');
    expect(mockInbox.items.get(tom)?.get(allowed)?.state).toBe('done');
    startMockSession(maya);
    await problem(
      await act(id, 'reopen', undefined, { 'If-Match': '"2"', 'X-CSRF-Token': 'bad' }),
      403,
      'forbidden',
    );
    endMockSession();
    await problem(await inverse(id, 'reopen', 2), 401, 'unauthenticated');
  });
});

function required<T>(value: T | undefined): T {
  if (value === undefined) throw new Error('Expected a value');
  return value;
}
