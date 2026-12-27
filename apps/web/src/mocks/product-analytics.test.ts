import { describe, expect, it } from 'vitest';
import { resetMockProduct } from './product-analytics';
import { endMockSession, startMockSession } from './state';
import { mockServer, request, tom } from './test-helpers';

mockServer(resetMockProduct);

const json = async <T>(response: Response): Promise<T> => (await response.json()) as T;
const get = async <T>(path: string): Promise<T> => json<T>(await request(path));
interface Series {
  points: { t: string; value: number }[];
}

describe('the Product analytics mock (DT6a E2)', () => {
  it('lists the four dashboard metrics, then a draft, a deprecated and a web one', async () => {
    const list = await get<{ items: { key: string; slug: string; status: string }[] }>(
      'analytics/catalog/metrics',
    );
    expect(list.items.map((m) => [m.key, m.slug, m.status])).toEqual([
      ['MET-1', 'weekly_active_workspaces', 'certified'],
      ['MET-2', 'activation_rate', 'certified'],
      ['MET-3', 'imports_per_week', 'certified'],
      ['MET-4', 'quality_check_pass_rate', 'certified'],
      ['MET-5', 'invites_per_workspace', 'draft'],
      ['MET-6', 'legacy_signups', 'deprecated'],
      ['MET-7', 'docs_visitors', 'certified'],
    ]);
    const view = await get<{ direction: string; spec: { format: string; grain: string } }>(
      'analytics/catalog/metrics/MET-2',
    );
    expect(view).toMatchObject({
      direction: 'increase',
      spec: { format: 'percent', grain: 'week' },
    });
  });

  it('answers a metric query with twelve weekly points ending the week of Oct 12', async () => {
    const response = await request('analytics/metrics/MET-2:query', 'POST', {
      range: { last: '12w' },
      grain: 'week',
    });
    const body = await json<{ series: Series[]; meta: { format: string; version: number } }>(
      response,
    );
    const points = body.series[0]?.points ?? [];
    expect(points).toHaveLength(12);
    expect(points[0]).toMatchObject({ t: '2026-07-27T00:00:00.000Z', value: 0.241 });
    expect(points.at(-1)).toMatchObject({ t: '2026-10-12T00:00:00.000Z', value: 0.336 });
    expect(body.meta).toMatchObject({ format: 'percent', version: 1 });
  });

  it('honours a shorter range and adds the comparison series', async () => {
    const body = await json<{ series: Series[]; compare: Series[] }>(
      await request('analytics/metrics/MET-1:query', 'POST', {
        range: { last: '4w' },
        compare: 'previous_period',
      }),
    );
    expect(body.series[0]?.points.map((p) => p.value)).toEqual([241, 262, 281, 298]);
    expect(body.compare[0]?.points).toHaveLength(4);
  });

  it('narrows a metric by its filters, and keeps a ratio as it is (DT6b I5b)', async () => {
    const one = await json<{ series: Series[] }>(
      await request('analytics/metrics/MET-1:query', 'POST', {
        range: { last: '4w' },
        filters: [{ field: 'account.plan', op: 'eq', value: 'team' }],
      }),
    );
    expect(one.series[0]?.points.map((p) => p.value)).toEqual([121, 131, 141, 149]);
    const ratio = await json<{ series: Series[] }>(
      await request('analytics/metrics/MET-2:query', 'POST', {
        range: { last: '4w' },
        filters: [{ field: 'account.plan', op: 'eq', value: 'team' }],
      }),
    );
    expect(ratio.series[0]?.points.at(-1)?.value).toBe(0.336);
  });

  it('lists who dropped off a funnel step: workspaces always, people with analytics.pii (DT6b I5b)', async () => {
    const funnel = {
      kind: 'funnel',
      namespace: 'acme',
      range: { last: '30d' },
      window: '30d',
      unit: 'account',
      steps: [{ event: 'a' }, { event: 'b' }, { event: 'c' }],
      dropoff: { step: 2, limit: 3 },
    };
    const accounts = await json<{
      dropoff: { step: number; total: number; units: { unit: string; name?: string }[] };
    }>(await request('analytics:query', 'POST', funnel));
    expect(accounts.dropoff.step).toBe(2);
    expect(accounts.dropoff.total).toBeGreaterThan(3);
    expect(accounts.dropoff.units.map((u) => u.name)).toEqual([
      'Northwind Labs',
      'Birchwood Systems',
      'Cobalt Mill',
    ]);
    // The id stays in `unit`; the name to show is `name` (rule 6).
    expect(accounts.dropoff.units[0]?.unit).toMatch(/^acct_/);
    // Maya holds analytics.pii; Tom does not.
    const asMaya = await json<{ dropoff: { units: { unit: string; name: string }[] } }>(
      await request('analytics:query', 'POST', { ...funnel, unit: 'user' }),
    );
    expect(asMaya.dropoff.units[0]).toMatchObject({ name: 'Ada Berg' });
    endMockSession();
    startMockSession(tom);
    const asTom = await json<{ dropoff: { total: number; units: unknown[] } }>(
      await request('analytics:query', 'POST', { ...funnel, unit: 'user' }),
    );
    expect(asTom.dropoff.units).toEqual([]);
    expect(asTom.dropoff.total).toBeGreaterThan(0);
    const plain = await json<Record<string, unknown>>(
      await request('analytics:query', 'POST', { ...funnel, dropoff: undefined }),
    );
    expect(plain).not.toHaveProperty('dropoff');
  });

  it('serves the event registry: a definition, a property, deprecation and the plan (DT6b I2 mocks)', async () => {
    const base = 'analytics/catalog/events/acme';
    const plan = await get<{ strict: boolean; events: number; version: number }>(`${base}/plan`);
    expect(plan).toMatchObject({ strict: false, version: 1 });
    expect(plan.events).toBeGreaterThan(0);
    const def = await json<{ status: string; properties: { name: string }[] }>(
      await request(`${base}/repo_connected/properties/plan`, 'PATCH', {
        name: 'plan',
        value_type: 'string',
      }),
    );
    expect(def.properties.map((p) => p.name)).toEqual(['plan']);
    const gone = await json<{ status: string }>(
      await request(`${base}/repo_connected:deprecate`, 'POST', {}),
    );
    expect(gone.status).toBe('deprecated');
    expect((await get<{ version: number }>(`${base}/plan`)).version).toBe(3);
    expect((await request(`${base}/no_such_event`)).status).toBe(404);
    const strict = await json<{ strict: boolean }>(
      await request(`${base}/plan`, 'PATCH', { strict: true }),
    );
    expect(strict.strict).toBe(true);
    const versions = await get<{ version: number }[]>(`${base}/plan/versions`);
    expect(versions.map((v) => v.version)).toEqual([4, 3, 2, 1]);
  });

  it('refuses a metric query without a range and an unknown metric', async () => {
    expect((await request('analytics/metrics/MET-1:query', 'POST', {})).status).toBe(422);
    expect(
      (await request('analytics/metrics/MET-99:query', 'POST', { range: { last: '4w' } })).status,
    ).toBe(404);
  });

  it('lists the four annotations in date order and filters by kind', async () => {
    const all = await get<{ items: { ref: string; kind: string }[] }>('analytics/annotations');
    expect(all.items.map((a) => [a.ref, a.kind])).toEqual([
      ['T-195', 'data'],
      ['AB-11', 'experiment'],
      ['T-197', 'release'],
      ['AB-13', 'experiment'],
    ]);
    const exp = await get<{ items: unknown[] }>('analytics/annotations?kind=experiment');
    expect(exp.items).toHaveLength(2);
  });

  it('ranks what moved the activation rate: the task with numbers, experiments without', async () => {
    const response = await request('analytics/impact:query', 'POST', {
      metric_key: 'MET-2',
      from: '2026-07-27T00:00:00Z',
      to: '2026-10-19T00:00:00Z',
    });
    const { items } = await json<{
      items: { annotation_id: string; status: string; estimate?: number; ci_low?: number }[];
    }>(response);
    expect(items).toHaveLength(4);
    expect(items[0]).toMatchObject({ status: 'final', estimate: 0.042, ci_low: 0.026 });
    expect(items.slice(1).every((r) => r.estimate === undefined)).toBe(true);
    expect(items.slice(1).map((r) => r.status)).toEqual([
      'insufficient_data',
      'insufficient_data',
      'insufficient_data',
    ]);
  });

  it('answers an ad hoc funnel and a retention table, split by experiment arm on request', async () => {
    const funnel = await json<{ funnels: { segment: string; steps: { count: number }[] }[] }>(
      await request('analytics:query', 'POST', { kind: 'funnel' }),
    );
    expect(funnel.funnels).toHaveLength(1);
    expect(funnel.funnels[0]?.steps.map((s) => s.count)).toEqual([1240, 868, 702, 391, 164]);
    const split = await json<{ funnels: { segment: string }[] }>(
      await request('analytics:query', 'POST', { kind: 'funnel', breakdown: 'ab13' }),
    );
    expect(split.funnels.map((f) => f.segment)).toEqual(['control', 'B']);
    const retention = await json<{ cohorts: { size: number; share: number[] }[] }>(
      await request('analytics:query', 'POST', { kind: 'retention' }),
    );
    expect(retention.cohorts).toHaveLength(8);
    expect(retention.cohorts[5]).toMatchObject({ size: 163, share: [1, 0.7, 0.61] });
  });

  it('serves the Product health dashboard with four metric cards and two insights', async () => {
    const list = await get<{ items: { slug: string; cards: { kind: string }[] }[] }>(
      'product/dashboards',
    );
    expect(list.items.map((d) => d.slug)).toEqual(['product-health']);
    expect(list.items[0]?.cards.map((c) => c.kind)).toEqual([
      'metric',
      'metric',
      'metric',
      'metric',
      'insight',
      'insight',
    ]);
    const insights = await get<{ items: { kind: string }[] }>('product/insights');
    expect(insights.items.map((i) => i.kind).sort()).toEqual(['funnel', 'retention']);
  });

  it('lists dimensions and seen events', async () => {
    const dims = await get<{ items: { name: string }[] }>('analytics/catalog/dimensions');
    expect(dims.items.map((d) => d.name)).toContain('properties.*');
    const events = await get<{ event: string }[]>('analytics/catalog/events');
    expect(events[0]?.event).toBe('import_started');
  });
});
