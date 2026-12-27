import type { Paths } from '@wrapt/api-client/client';
import { describe, expect, it } from 'vitest';
import { mockInbox, raiseMockItem, resetMockInbox } from './inbox';
import { decodeCursor } from './http';
import { endMockSession, startMockSession } from './state';
import { mockServer, maya, tom, request } from './test-helpers';

type Page = Paths['/api/v1/inbox/items']['get']['responses'][200]['content']['application/json'];
type Item = Page['items'][number];
mockServer(resetMockInbox);
const list = async (tab = 'all', extra = ''): Promise<Page> =>
  (await request(`inbox/items?tab=${tab}${extra}`)).json() as Promise<Page>;
const batch = (body: unknown, key?: string) =>
  request('inbox/items:batchUpdate', 'POST', body, key ? { 'Idempotency-Key': key } : {});
const all = (): Item[] => [...(mockInbox.items.get(maya)?.values() ?? [])];

describe('Inbox mocks @SHL-FR-50 @SHL-FR-53 @SHL-FR-54 @SHL-FR-55 @SHL-FR-56', () => {
  it('seeds all classes, severities, condition, overflow, due dates and closed states', () => {
    expect(new Set(all().map((i) => i.class)).size).toBe(6);
    expect(new Set(all().map((i) => i.severity)).size).toBe(3);
    expect(all().some((i) => typeof i.due_at === 'string')).toBe(true);
    expect(all()).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ done_allowed: false, lifecycle: 'condition' }),
        expect.objectContaining({ overflow: true, subject_ref: null, title: 'More mentions' }),
        expect.objectContaining({ state: 'done' }),
        expect.objectContaining({ state: 'resolved' }),
        expect.objectContaining({ state: 'snoozed' }),
      ]),
    );
  });

  it('filters each tab and counts collapsed rows and unread representatives per user', async () => {
    const tabs = ['all', 'needs_action', 'mentions', 'review', 'done', 'snoozed'];
    const counts = (await (await request('inbox/counts')).json()) as Record<string, number>;
    for (const tab of tabs) {
      const rows = (await list(tab)).items;
      expect(counts[tab]).toBe(rows.length);
      expect(
        rows.every((i) =>
          tab === 'done'
            ? ['done', 'resolved'].includes(i.state)
            : i.state === (tab === 'snoozed' ? 'snoozed' : 'open'),
        ),
      ).toBe(true);
      if (tab === 'mentions')
        expect(rows.every((i) => ['assignment', 'mention'].includes(i.class))).toBe(true);
      if (tab === 'needs_action')
        expect(
          rows.every((i) =>
            ['review_request', 'action_item', 'decision_due', 'alert'].includes(i.class),
          ),
        ).toBe(true);
      if (tab === 'review') expect(rows.every((i) => i.class === 'review_request')).toBe(true);
    }
    expect(counts.unread).toBe((await list()).items.filter((i) => i.seen_at == null).length);
    startMockSession(tom);
    expect((await list()).items.some((i) => all().some((m) => m.id === i.id))).toBe(false);
  });

  it('uses the newest group member and counts open and snoozed members; closed tabs never collapse', async () => {
    const group = all().find((i) => i.group_key)?.group_key;
    expect(group).toMatch(/^comments\.reply:/);
    const members = all().filter((i) => i.group_key === group && i.state === 'open');
    expect(members).toHaveLength(3);
    const newest = [...members].sort(
      (a, b) => b.created_at.localeCompare(a.created_at) || b.id.localeCompare(a.id),
    )[0];
    expect((await list()).items.filter((i) => i.group_key === group)).toEqual([
      expect.objectContaining({ id: newest?.id, group_count: 3 }),
    ]);
    const until = new Date(Date.now() + 3600_000).toISOString();
    await batch({
      ids: [required(members[0]).id, required(members[1]).id],
      action: 'snooze',
      until,
    });
    expect((await list()).items.find((i) => i.group_key === group)?.group_count).toBe(3);
    expect((await list('snoozed')).items.filter((i) => i.group_key === group)).toHaveLength(2);
    await batch({ group_keys: [group], action: 'done' });
    expect((await list('done')).items.filter((i) => i.group_key === group)).toHaveLength(3);
  });

  it('orders needs action by severity, due date with null last, then newest and id', async () => {
    mockInbox.items.set(maya, new Map());
    const specs: Partial<Item>[] = [
      { id: 'a', severity: 'warn', due_at: null },
      { id: 'b', severity: 'bad', due_at: null },
      { id: 'c', severity: 'bad', due_at: '2026-11-01T09:00:00Z' },
      { id: 'd', severity: 'bad', due_at: '2026-10-25T09:00:00Z' },
      { id: 'e', severity: 'bad', due_at: '2026-10-25T09:00:00Z' },
      { id: 'f', severity: 'info', due_at: '2026-10-25T09:00:00Z' },
    ];
    for (const spec of specs)
      raiseMockItem(maya, { class: 'action_item', created_at: '2026-10-24T09:00:00Z', ...spec });
    expect((await list('needs_action')).items.map((i) => i.id)).toEqual([
      'e',
      'd',
      'c',
      'b',
      'a',
      'f',
    ]);
  });

  it('@SHL-FR-50 pages Snoozed by wake time with null at epoch and ascending ids across a tied cursor boundary', async () => {
    mockInbox.items.set(maya, new Map());
    const specs = [
      { id: 'late', snoozed_until: '2026-10-28T09:00:00Z', created_at: '2026-10-24T12:00:00Z' },
      { id: 'tie-b', snoozed_until: '2026-10-26T09:00:00Z', created_at: '2026-10-24T11:00:00Z' },
      { id: 'epoch', snoozed_until: null, created_at: '2026-10-24T10:00:00Z' },
      { id: 'tie-a', snoozed_until: '2026-10-26T09:00:00Z', created_at: '2026-10-24T09:00:00Z' },
    ];
    for (const spec of specs) {
      const item = raiseMockItem(maya, spec);
      item.state = 'snoozed';
    }
    const first = await list('snoozed', '&limit=2');
    expect(first.items.map((item) => item.id)).toEqual(['epoch', 'tie-a']);
    expect(decodeCursor(required(first.next_cursor))).toEqual({
      tab: 'snoozed',
      last: { snoozed_until: '2026-10-26T09:00:00Z', id: 'tie-a' },
    });
    // Removing the boundary row must not change which tied member the cursor selects next.
    mockInbox.items.get(maya)?.delete('tie-a');
    const second = await list(
      'snoozed',
      `&limit=2&cursor=${encodeURIComponent(required(first.next_cursor))}`,
    );
    expect(second.items.map((item) => item.id)).toEqual(['tie-b', 'late']);
    expect(second.next_cursor).toBeNull();
  });

  it('keyset pages across three pages survive removal and insertion before the cursor', async () => {
    mockInbox.items.set(maya, new Map());
    for (let n = 1; n <= 7; n++)
      raiseMockItem(maya, { id: String(n), created_at: `2026-10-24T09:00:0${String(n)}Z` });
    const first = await list('all', '&limit=3');
    await batch({ ids: ['7'], action: 'done' });
    raiseMockItem(maya, { id: '8', created_at: '2026-10-24T09:00:08Z' });
    const second = await list(
      'all',
      `&limit=3&cursor=${encodeURIComponent(required(first.next_cursor))}`,
    );
    const third = await list(
      'all',
      `&limit=3&cursor=${encodeURIComponent(required(second.next_cursor))}`,
    );
    expect([...first.items, ...second.items, ...third.items].map((i) => i.id)).toEqual([
      '7',
      '6',
      '5',
      '4',
      '3',
      '2',
      '1',
    ]);
    expect(third.next_cursor).toBeNull();
    expect(
      (
        await request(
          `inbox/items?tab=done&cursor=${encodeURIComponent(required(first.next_cursor))}`,
        )
      ).status,
    ).toBe(422);
  });

  it.each([
    'limit=0',
    'limit=201',
    'limit=1.5',
    'limit=no',
    'tab=no',
    'cursor=no',
    'limit=1&limit=2',
    'extra=1',
  ])('rejects invalid query %s', async (query) => {
    expect((await request(`inbox/items?${query}`)).status).toBe(422);
  });

  it('applies batches atomically, refuses conditions, and allows overflow done and closed no-ops', async () => {
    const blocked = required(all().find((i) => !i.done_allowed));
    const ordinary = required(
      all().find((i) => i.state === 'open' && i.done_allowed && !i.overflow),
    );
    expect((await batch({ ids: [ordinary.id, blocked.id], action: 'done' })).status).toBe(409);
    expect(mockInbox.items.get(maya)?.get(ordinary.id)?.state).toBe('open');
    const overflow = required(all().find((i) => i.overflow));
    expect((await batch({ ids: [overflow.id], action: 'done' })).status).toBe(200);
    const closed = required(all().find((i) => i.state === 'resolved'));
    const before = structuredClone(closed);
    await batch({ ids: [closed.id], action: 'done' });
    expect(mockInbox.items.get(maya)?.get(closed.id)).toEqual(before);
    expect(
      (
        await batch({
          ids: [ordinary.id, closed.id],
          action: 'snooze',
          until: new Date(Date.now() + 3600_000).toISOString(),
        })
      ).status,
    ).toBe(409);
    expect(mockInbox.items.get(maya)?.get(ordinary.id)?.state).toBe('open');
  });

  it('rejects expanded groups over the 200 cap without changing any item', async () => {
    mockInbox.items.set(maya, new Map());
    for (let n = 0; n < 201; n++) raiseMockItem(maya, { group_key: 'large' });
    const response = await batch({ group_keys: ['large'], action: 'done' });
    expect(response.status).toBe(422);
    expect(JSON.stringify(await response.json())).toContain('200');
    expect(all().every((i) => i.state === 'open')).toBe(true);
    expect(
      (
        await batch({
          ids: all()
            .slice(0, 200)
            .map((i) => i.id),
          action: 'seen',
        })
      ).status,
    ).toBe(200);
  });

  it('validates snooze bounds, missing targets and unknown ids or groups', async () => {
    const id = required(all()[0]).id;
    for (const until of [
      undefined,
      'bad',
      new Date(Date.now() - 1).toISOString(),
      new Date(Date.now() + 91 * 86400_000).toISOString(),
    ]) {
      expect((await batch({ ids: [id], action: 'snooze', until })).status).toBe(422);
    }
    expect((await batch({ action: 'done' })).status).toBe(422);
    expect((await batch({ ids: ['missing'], action: 'done' })).status).toBe(404);
    expect((await batch({ group_keys: ['missing'], action: 'done' })).status).toBe(404);
  });

  it('replays the first batch result and supports single item actions, seen and unread', async () => {
    const id = required(all().find((i) => i.done_allowed && i.state === 'open')).id;
    const body = { ids: [id], action: 'seen' };
    const first: unknown = await (await batch(body, 'batch-key')).json();
    await request(`inbox/items/${id}:unread`, 'POST');
    expect(await (await batch(body, 'batch-key')).json()).toEqual(first);
    expect(mockInbox.items.get(maya)?.get(id)?.seen_at).toBeNull();
    const reused = await batch({ ...body, action: 'done' }, 'batch-key');
    expect(reused.status).toBe(422);
    expect(await reused.json()).toMatchObject({ code: 'idempotency_key_reused' });
    expect(
      (
        await request(`inbox/items/${id}:snooze`, 'POST', {
          until: new Date(Date.now() + 3600_000).toISOString(),
        })
      ).status,
    ).toBe(200);
    expect((await request(`inbox/items/${id}:done`, 'POST')).status).toBe(200);
  });

  it('requires a session and CSRF for writes and hides other users items', async () => {
    const id = required(all()[0]).id;
    expect(
      (
        await request(
          'inbox/items:batchUpdate',
          'POST',
          { ids: [id], action: 'done' },
          { 'X-CSRF-Token': 'bad' },
        )
      ).status,
    ).toBe(403);
    startMockSession(tom);
    expect((await batch({ ids: [id], action: 'seen' })).status).toBe(404);
    endMockSession();
    expect((await request('inbox/counts')).status).toBe(401);
  });

  it('defaults to 50 rows, accepts 200, caps explicit ids and deduplicates targets', async () => {
    mockInbox.items.set(maya, new Map());
    for (let n = 0; n < 201; n++) raiseMockItem(maya, { group_key: null });
    const ids = all().map((i) => i.id);
    expect((await list()).items).toHaveLength(50);
    expect((await list('all', '&limit=200')).items).toHaveLength(200);
    expect((await batch({ ids, action: 'seen' })).status).toBe(422);
    const response = await batch({
      ids: [...ids.slice(0, 200), ...ids.slice(0, 200)],
      action: 'seen',
    });
    expect(response.status).toBe(200);
    expect(((await response.json()) as { items: Item[] }).items).toHaveLength(200);
  });

  it('keeps cursors independent of Unicode content and marks done or snoozed rows seen', async () => {
    mockInbox.items.set(maya, new Map());
    const first = raiseMockItem(maya, {
      title: '日本のサンプル 🔔',
      created_at: '2026-10-24T09:02:00Z',
    });
    const second = raiseMockItem(maya, {
      title: 'A second sample',
      created_at: '2026-10-24T09:01:00Z',
    });
    const page = await list('all', '&limit=1');
    expect(
      (
        await list('all', `&limit=1&cursor=${encodeURIComponent(required(page.next_cursor))}`)
      ).items.map((i) => i.id),
    ).toEqual([second.id]);
    await batch({ ids: [first.id], action: 'done' });
    await batch({
      ids: [second.id],
      action: 'snooze',
      until: new Date(Date.now() + 3600_000).toISOString(),
    });
    expect(typeof mockInbox.items.get(maya)?.get(first.id)?.seen_at).toBe('string');
    expect(typeof mockInbox.items.get(maya)?.get(second.id)?.seen_at).toBe('string');
  });

  it('checks the current subject visibility on reads, counts and atomic actions', async () => {
    const visible = raiseMockItem(tom, { subject_ref: 'T-1' });
    const restricted = raiseMockItem(tom, { subject_ref: 'C-41' });
    startMockSession(tom);
    expect((await list()).items.map((i) => i.id)).toEqual([visible.id]);
    expect(await (await request('inbox/counts')).json()).toMatchObject({ all: 1, unread: 1 });
    expect((await batch({ ids: [visible.id, restricted.id], action: 'done' })).status).toBe(404);
    expect(mockInbox.items.get(tom)?.get(visible.id)?.state).toBe('open');
  });
});

function required<T>(value: T | undefined | null): T {
  if (value == null) throw new Error('Expected a value');
  return value;
}
