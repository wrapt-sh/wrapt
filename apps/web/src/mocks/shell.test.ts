import { describe, expect, it, vi } from 'vitest';
import { mockServer, request, maya, tom } from './test-helpers';
import { resetMockComments } from './comments';
import { raiseMockItem, resetMockInbox, mockInbox } from './inbox';
import { mockState, startMockSession, endMockSession } from './state';
import { emitNotify, subIdsFor } from './realtime';

mockServer(() => {
  resetMockInbox();
  resetMockComments();
});

describe('preferences and batch refs @SHL-FR-73', () => {
  it('reads preferences and merges channel choices, removing null without affecting siblings', async () => {
    expect(await (await request('me/preferences')).json()).toEqual(mockState.preferences);
    const patch = (body: unknown, version = '"1"') =>
      request('me/preferences', 'PATCH', body, { 'If-Match': version });
    const response = await patch({
      notifications: { mention: { email_immediate: true, push: false } },
    });
    expect(response.status).toBe(200);
    expect(response.headers.get('ETag')).toBe('"2"');
    expect((await patch({ theme: 'dark' })).status).toBe(412);
    expect((await patch({ expected_version: 1 }, '"2"')).status).toBe(422);
    expect(
      (await request('me/preferences', 'PATCH', { expected_version: 1, theme: 'dark' })).status,
    ).toBe(412);
    await patch({ notifications: { mention: { email_immediate: null } } }, '"2"');
    expect(mockState.preferences.notifications).toEqual({ mention: { push: false } });
    expect((await patch({ notifications: { mention: { in_app: false } } }, '"3"')).status).toBe(
      422,
    );
    await patch({ time_zone: 'Europe/Berlin' }, '"3"');
    await patch({ time_zone: null }, '"4"');
    expect(mockState.preferences.time_zone).toBeNull();
  });

  it('resolves 1..100 refs in request order and follows role visibility', async () => {
    expect(await (await request('refs:resolve?refs=T-1,T-205,T-9999,T-1')).json()).toMatchObject({
      items: [
        { ref: 'T-1', state: 'active' },
        { ref: 'T-205', state: 'active' },
        { ref: 'T-9999', state: 'unavailable' },
        { ref: 'T-1', state: 'active' },
      ],
    });
    expect((await request('refs:resolve?refs=')).status).toBe(422);
    expect(
      (await request(`refs:resolve?refs=${Array.from({ length: 101 }, () => 'T-1').join(',')}`))
        .status,
    ).toBe(422);
    startMockSession(tom);
    expect(await (await request('refs:resolve?refs=C-41')).json()).toMatchObject({
      items: [{ state: 'restricted', title: null }],
    });
    endMockSession();
    expect((await request('refs:resolve?refs=T-1')).status).toBe(401);
  });

  it.each([
    { notifications: [] },
    { notifications: { mention: null } },
    { notifications: { mention: { push: 'yes' } } },
    { notifications: { unknown: { push: true } } },
  ])('refuses malformed notification choices %j without changing preferences', async (body) => {
    const before = structuredClone(mockState.preferences);
    expect((await request('me/preferences', 'PATCH', body)).status).toBe(422);
    expect(mockState.preferences).toEqual(before);
  });
});

describe('notify routing @SHL-FR-56 @SHL-FR-32', () => {
  it('sends subscription ids only to matching sockets and emits actual item/comment changes', async () => {
    const socket = new WebSocket(`${location.origin.replace(/^http/, 'ws')}/api/v1/ws`);
    const frames: Record<string, unknown>[] = [];
    socket.addEventListener('message', (e) =>
      frames.push(JSON.parse(String(e.data)) as Record<string, unknown>),
    );
    await new Promise<void>((resolve) => {
      socket.addEventListener(
        'open',
        () => {
          resolve();
        },
        { once: true },
      );
    });
    socket.send(
      JSON.stringify({
        t: 'hello',
        client: 'test',
        subs: [
          { id: 'mine', topic: 'user:me' },
          { id: 'activity', topic: 'activity:T-1' },
        ],
      }),
    );
    await vi.waitFor(() => {
      expect(subIdsFor('user:me')).toContain('mine');
    });
    try {
      emitNotify('activity:T-2', { kind: 'comments.comment.created', ref: 'T-2' });
      const item = raiseMockItem(maya, { title: 'New' });
      raiseMockItem(tom, { title: 'Other user' });
      await request('inbox/items:batchUpdate', 'POST', { ids: [item.id], action: 'seen' });
      await request('inbox/items:batchUpdate', 'POST', { ids: [item.id], action: 'unread' });
      await request('inbox/items:batchUpdate', 'POST', {
        ids: [item.id],
        action: 'snooze',
        until: new Date(Date.now() + 3600_000).toISOString(),
      });
      await request('inbox/items:batchUpdate', 'POST', { ids: [item.id], action: 'done' });
      const created = (await (
        await request('comments', 'POST', { subject: 'T-1', body_md: 'Hello @tom' })
      ).json()) as { id: string };
      await request(`comments/${created.id}`, 'PATCH', { body_md: 'Edited' });
      await request(`comments/${created.id}`, 'DELETE');
      await vi.waitFor(() => {
        expect(frames.filter((f) => f.t === 'notify')).toHaveLength(6);
      });
      const notices = frames.filter((f) => f.t === 'notify');
      for (const [index, kind] of ['created', 'snoozed', 'done'].entries()) {
        expect(notices[index]).toMatchObject({ kind: `inbox.item.${kind}`, sub: 'mine' });
      }
      for (const [index, kind] of ['created', 'edited', 'deleted'].entries()) {
        expect(notices[index + 3]).toMatchObject({
          kind: `comments.comment.${kind}`,
          ref: 'T-1',
          id: created.id,
          sub: 'activity',
        });
      }
      expect(
        [...(mockInbox.items.get(tom)?.values() ?? [])].some(
          (i) => i.type_id === 'comments.mention',
        ),
      ).toBe(true);
    } finally {
      socket.close();
    }
  });
});
