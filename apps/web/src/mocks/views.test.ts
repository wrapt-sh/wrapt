import type { Paths } from '@wrapt/api-client/client';
import { describe, expect, it } from 'vitest';
import { resetMockViews } from './views';
import { startMockSession } from './state';
import { maya, tom, gwen, mockServer, request } from './test-helpers';

type View =
  Paths['/api/v1/views']['get']['responses'][200]['content']['application/json']['items'][number];
mockServer(resetMockViews);
const create = (body: unknown = {}) =>
  request('views', 'POST', { collection: 'inbox', name: 'Unread', query: {}, ...(body as object) });
const list = async (): Promise<{ items: View[] }> =>
  (await request('views?collection=inbox')).json() as Promise<{ items: View[] }>;

describe('saved view mocks @SHL-FR-27', () => {
  it('creates, filters, ranks, renames and deletes with versions and merge patches', async () => {
    const response = await create({
      query: { text: 'hello', limit: 20 },
      layout: { tab: 'all', nested: { x: 1, y: 2 } },
    });
    expect(response.status).toBe(201);
    const view = (await response.json()) as View;
    expect(view).toMatchObject({ owner_id: maya, version: 1, shared: false });
    const update = await request(
      `views/${view.id}`,
      'PATCH',
      { name: 'Renamed', query: { text: null }, layout: { nested: { x: null } } },
      { 'If-Match': '"1"' },
    );
    expect(await update.json()).toMatchObject({
      name: 'Renamed',
      query: { limit: 20 },
      layout: { tab: 'all', nested: { y: 2 } },
      version: 2,
    });
    expect(
      (await request(`views/${view.id}`, 'PATCH', { name: 'Stale' }, { 'If-Match': '"1"' })).status,
    ).toBe(412);
    expect(
      (await request(`views/${view.id}`, 'DELETE', undefined, { 'If-Match': '"1"' })).status,
    ).toBe(412);
    await create({ name: 'First', rank: -1 });
    await create({ collection: 'notes', name: 'Elsewhere' });
    expect((await list()).items.map((v) => v.name)).toEqual(['First', 'Renamed']);
    expect(
      (await request(`views/${view.id}`, 'DELETE', undefined, { 'If-Match': '"2"' })).status,
    ).toBe(204);
  });

  it('enforces ownership and shared visibility for members, admins and guests', async () => {
    const shared = (await (await create({ shared: true })).json()) as View;
    await create({ name: 'Private' });
    startMockSession(tom);
    expect((await list()).items.map((i) => i.id)).toEqual([shared.id]);
    expect((await request(`views/${shared.id}`, 'PATCH', { name: 'No' })).status).toBe(403);
    expect((await request(`views/${shared.id}`, 'DELETE')).status).toBe(403);
    const tomShared = (await (await create({ shared: true })).json()) as View;
    startMockSession(gwen);
    expect((await list()).items).toEqual([]);
    expect((await create({ shared: true })).status).toBe(403);
    const own = (await (await create()).json()) as View;
    expect((await request(`views/${own.id}`, 'PATCH', { shared: true })).status).toBe(403);
    startMockSession(maya);
    expect((await request(`views/${tomShared.id}`, 'DELETE')).status).toBe(204);
  });

  it.each([
    [],
    null,
    { bogus: true },
    { text: 3 },
    { limit: 0 },
    { filter: { field: 'class' } },
    { sort: 'bad' },
  ])('rejects invalid QueryRequest %j', async (query) => {
    expect((await create({ query })).status).toBe(422);
  });

  it('validates collection, names, layout and CSRF; unknown views are 404', async () => {
    for (const body of [
      { collection: 'Bad' },
      { name: '  ' },
      { name: 'a'.repeat(121) },
      { layout: [] },
      { layout: { x: 'a'.repeat(16400) } },
    ]) {
      expect((await create(body)).status).toBe(422);
    }
    expect((await request('views?collection=inbox&collection=inbox')).status).toBe(422);
    expect((await request('views/missing', 'DELETE')).status).toBe(404);
    expect((await request('views', 'POST', {}, { 'X-CSRF-Token': 'bad' })).status).toBe(403);
  });
});
