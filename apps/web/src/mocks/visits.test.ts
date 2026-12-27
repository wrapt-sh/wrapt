import { describe, expect, it } from 'vitest';
import { resolveMockRef } from './refs';
import { resetMockVisits, seedMockHomeVisits } from './visits';
import { endMockSession, startMockSession } from './state';
import { gwen, mockServer, request, tom } from './test-helpers';

mockServer(resetMockVisits);

const refs = async (query = '') =>
  ((await (await request(`me/visits${query}`)).json()) as { items: { ref: string }[] }).items.map(
    (i) => i.ref,
  );

describe('visits mocks (home-launchpad HL1)', () => {
  it('records canonical key refs per person, newest first, and moves a repeat to the top', async () => {
    for (const ref of ['T-205', 'n-4#b7f3', 'L-3/run-42', 'T-205']) {
      expect((await request('me/visits', 'POST', { ref })).status).toBe(204);
    }
    expect(await refs()).toEqual(['T-205', 'L-3/run-42', 'N-4']);
    expect(await refs('?limit=1')).toEqual(['T-205']);
    expect((await request('me/visits?limit=51')).status).toBe(400);
    endMockSession();
    startMockSession(tom);
    expect(await refs()).toEqual([]);
  });

  it('refuses external and malformed refs, and guests', async () => {
    for (const ref of ['stripe:main:cus_1', 'not a ref']) {
      expect((await request('me/visits', 'POST', { ref })).status).toBe(422);
    }
    endMockSession();
    startMockSession(gwen);
    expect((await request('me/visits', 'POST', { ref: 'T-205' })).status).toBe(403);
    expect((await request('me/visits')).status).toBe(403);
  });

  it("seeds Maya's day for Home's Jump back in, only when asked, with refs she can open", async () => {
    expect(await refs()).toEqual([]);
    seedMockHomeVisits();
    const seeded = await refs();
    expect(seeded).toEqual(['N-4', 'TH-2', 'M-41', 'B-7', 'C-7']);
    for (const ref of seeded) {
      expect((await resolveMockRef(ref))?.state, ref).toBe('active');
    }
    expect((await resolveMockRef('C-7'))?.title).toBe('Larkspur Bank');
    // A visit she makes afterwards goes on top; seeding again keeps it.
    expect((await request('me/visits', 'POST', { ref: 'T-205' })).status).toBe(204);
    seedMockHomeVisits();
    expect((await refs())[0]).toBe('T-205');
    endMockSession();
    startMockSession(tom);
    expect(await refs()).toEqual([]);
  });
});
