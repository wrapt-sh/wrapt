import type { AdminGrant, Bootstrap } from '@wrapt/api-client/platform';
import { describe, expect, it } from 'vitest';
import { MOCK_USERS } from './fixtures';
import { endMockSession, mockState, resetMockState, startMockSession } from './state';
import { maya, mockServer, request, required, tom } from './test-helpers';

mockServer(() => undefined);

const bootstrap = async () => (await (await request('bootstrap')).json()) as Bootstrap;
const list = async () =>
  ((await (await request('admin/grants')).json()) as { items: AdminGrant[] }).items;
const mayaRevenue = async () =>
  required((await list()).find((g) => g.user_id === maya && g.data_class === 'revenue'));

describe('mock admin grants (admin-grants D5)', () => {
  it('lists the seeded grants with the granter named', async () => {
    const items = await list();
    expect(items).toHaveLength(3);
    expect(items.every((g) => g.revoked_at === null && g.granted_by.name === 'Maya Lind')).toBe(
      true,
    );
  });

  it('follows a revoke and a grant in one session: bootstrap and a Revenue route', async () => {
    expect((await bootstrap()).data_classes).toContain('revenue');
    expect((await request('revenue/status')).status).not.toBe(403);
    const grant = await mayaRevenue();
    const revoked = await request(`admin/grants/${grant.id}`, 'PATCH', { revoked: true });
    expect(revoked.status).toBe(200);
    expect(((await revoked.json()) as AdminGrant).revoked_at).not.toBeNull();
    expect((await bootstrap()).data_classes).not.toContain('revenue');
    expect((await request('revenue/status')).status).toBe(403);
    const again = await request('admin/grants', 'POST', {
      user_id: maya,
      data_class: 'revenue',
      reason: 'Monthly review',
    });
    expect(again.status).toBe(201);
    expect((await bootstrap()).data_classes).toContain('revenue');
    expect((await request('revenue/status')).status).not.toBe(403);
  });

  it('restores the seeded grants on reset', async () => {
    const grant = await mayaRevenue();
    await request(`admin/grants/${grant.id}`, 'PATCH', { revoked: true });
    expect(await list()).toHaveLength(2);
    resetMockState();
    expect(await list()).toHaveLength(3);
    expect(mockState.grants).toHaveLength(MOCK_USERS[0]?.dataClasses.length ?? 0);
  });

  it('answers the errors of the API: 404, 409, 422', async () => {
    const body = { data_class: 'revenue', reason: 'Because' };
    expect((await request('admin/grants', 'POST', { ...body, user_id: 'nobody' })).status).toBe(
      404,
    );
    expect((await request('admin/grants', 'POST', { ...body, user_id: maya })).status).toBe(409);
    expect(
      (await request('admin/grants', 'POST', { ...body, user_id: tom, reason: ' ' })).status,
    ).toBe(422);
    const grant = await mayaRevenue();
    expect((await request(`admin/grants/${grant.id}`, 'PATCH', {})).status).toBe(422);
    expect((await request('admin/grants/none', 'PATCH', { revoked: true })).status).toBe(404);
  });

  it('refuses a stale sign-in on both writes and a non-admin on all three', async () => {
    const grant = await mayaRevenue();
    mockState.stepUpRequired = true;
    const post = await request('admin/grants', 'POST', {
      user_id: tom,
      data_class: 'revenue',
      reason: 'x',
    });
    expect(post.status).toBe(403);
    expect(((await post.json()) as { code: string }).code).toBe('step_up_required');
    const patch = await request(`admin/grants/${grant.id}`, 'PATCH', { revoked: true });
    expect(((await patch.json()) as { code: string }).code).toBe('step_up_required');
    mockState.stepUpRequired = false;
    endMockSession();
    startMockSession(tom);
    for (const [path, method] of [
      ['admin/grants', 'GET'],
      ['admin/grants', 'POST'],
      [`admin/grants/${grant.id}`, 'PATCH'],
    ] as const) {
      const res = await request(path, method, method === 'GET' ? undefined : {});
      expect(res.status).toBe(403);
      expect(((await res.json()) as { code: string }).code).toBe('forbidden');
    }
  });
});
