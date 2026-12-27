import { describe, expect, it } from 'vitest';
import { resetMockProduct } from './product-analytics';
import { endMockSession, startMockSession } from './state';
import { mockServer, request, tom } from './test-helpers';

mockServer(resetMockProduct);

interface List {
  items: {
    account_id: string;
    name: string;
    weekly_active_users: number;
    company?: { key: string; name: string; stage?: { key: string; label: string } } | null;
    metrics: { key: string; value: number }[];
    revenue?: { mrr_cents: number; plan?: string } | null;
  }[];
  columns: { key: string; label: string }[];
  revenue: boolean;
  total: number;
  next_cursor?: string | null;
}

const get = async <T>(path: string): Promise<T> => (await request(path)).json() as Promise<T>;

describe('the Workspaces mock (DT6b I3)', () => {
  it('lists the mockup workspaces by weekly active users with company chips and two metrics', async () => {
    const list = await get<List>('product/workspaces');
    expect(list.items.map((w) => [w.name, w.weekly_active_users])).toEqual([
      ['pinecrest', 96],
      ['northwind', 31],
      ['fernhill', 28],
      ['quillstack', 22],
      ['tessellate-trial', 4],
      ['kestrel-trial', 3],
    ]);
    expect(list.columns.map((c) => c.label)).toEqual(['Imports, 7d', 'Quality Check runs, 7d']);
    const northwind = list.items.find((w) => w.name === 'northwind');
    expect(northwind?.company).toMatchObject({ key: 'C-8', name: 'Northwind Logistics' });
    expect(northwind?.company?.stage?.label).toBe('Pilot');
    expect(northwind?.metrics.map((m) => m.value)).toEqual([212, 41]);
  });

  it('shows MRR and plan only to callers with the revenue class', async () => {
    // Maya (the first mock user) holds revenue; Tom does not.
    const asMaya = await get<List>('product/workspaces');
    expect(asMaya.revenue).toBe(true);
    expect(asMaya.items.find((w) => w.name === 'northwind')?.revenue).toMatchObject({
      mrr_cents: 450_000,
      plan: 'Team',
    });
    endMockSession();
    startMockSession(tom);
    const asTom = await get<List>('product/workspaces');
    expect(asTom.revenue).toBe(false);
    expect(asTom.items.every((w) => !w.revenue)).toBe(true);
  });

  it('pages, searches and refuses a bad limit', async () => {
    const first = await get<List>('product/workspaces?limit=4');
    expect(first.items).toHaveLength(4);
    expect(first.next_cursor).toBe('o:4');
    const rest = await get<List>('product/workspaces?limit=4&cursor=o:4');
    expect(rest.items.map((w) => w.name)).toEqual(['tessellate-trial', 'kestrel-trial']);
    expect(rest.next_cursor ?? null).toBeNull();
    expect((await get<List>('product/workspaces?q=north')).items).toHaveLength(1);
    expect((await request('product/workspaces?limit=0')).status).toBe(422);
  });

  it('reads one workspace with 28 days of activity', async () => {
    const detail = await get<{ workspace: { name: string }; activity: { date: string }[] }>(
      'product/workspaces/acme/pinecrest',
    );
    expect(detail.workspace.name).toBe('pinecrest');
    expect(detail.activity).toHaveLength(28);
    expect((await request('product/workspaces/acme/ghost')).status).toBe(404);
  });
});
