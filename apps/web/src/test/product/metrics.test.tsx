import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { problem } from '@/mocks/http';
import { mockProduct, type ImpactReadout } from '@/mocks/product-analytics';
import { mockWeb } from '@/mocks/web-analytics';
import { runAxe } from '../axe';
import { open, server, setupProductWorld } from './harness';

setupProductWorld();

/** The mock's weeks end on Oct 12 2026; the range of the queries is read from the clock. */
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date('2026-10-20T12:00:00Z'));
});
afterEach(() => {
  vi.useRealTimers();
  server.events.removeAllListeners();
});

interface Seen {
  method: string;
  path: string;
  search: URLSearchParams;
  body: unknown;
}

/** Every request the screen makes from now on, with its JSON body once it has been read. */
function record(): Seen[] {
  const seen: Seen[] = [];
  server.events.on('request:start', ({ request }) => {
    const url = new URL(request.url);
    const entry: Seen = {
      method: request.method,
      path: url.pathname,
      search: url.searchParams,
      body: undefined,
    };
    seen.push(entry);
    if (request.method === 'POST')
      void request
        .clone()
        .json()
        .then(
          (b: unknown) => {
            entry.body = b;
          },
          () => undefined,
        );
  });
  return seen;
}

const seriesCalls = (seen: Seen[], key: string) =>
  seen.filter((s) => s.path === `/api/v1/analytics/metrics/${key}:query`);
/** The main chart's queries: the tabs ask for four buckets. */
const chartCalls = (seen: Seen[], key: string) =>
  seriesCalls(seen, key).filter(
    (s) => (s.body as { range?: { last?: string } } | undefined)?.range?.last !== '4w',
  );
const lastBody = (calls: Seen[]) =>
  calls[calls.length - 1]?.body as Record<string, unknown> | undefined;

const tabs = () => screen.findByRole('group', { name: 'Metrics on this dashboard' });
const tab = (name: RegExp | string) => screen.findByRole('button', { name });
const panel = (name: string) => screen.findByRole('region', { name });
const markers = () => screen.queryAllByRole('button', { name: /^Annotation \d/ });

async function view(url = '/product', session?: { user: number }) {
  const opened = await open(url, session);
  await tabs();
  await tab(/Activation rate/);
  return opened;
}

const nth = <T,>(items: readonly T[], i: number): T => {
  const item = items[i];
  if (item === undefined) throw new Error(`no item ${String(i)}`);
  return item;
};
/** The list row a text sits in. */
const rowOf = (el: HTMLElement): HTMLElement => {
  const row = el.closest('li');
  if (!row) throw new Error('not in a row');
  return row;
};

const id = (n: number) => `00000000-0000-7000-8000-${String(n).padStart(12, '0')}`;
const readout = (n: number, extra: Partial<ImpactReadout>): ImpactReadout => ({
  annotation_id: id(n),
  metric_key: 'MET-2',
  metric_version: 1,
  method: 'pre/post (observational)',
  status: 'final',
  trend_disagrees: false,
  confounders: [],
  flags: [],
  checked_dimensions: [],
  ...extra,
});

describe('Product analytics Metrics: metric tabs (DT6a F1)', () => {
  it('shows the four dashboard metrics with their last value and change', async () => {
    await view();
    const waw = await tab(/Weekly active workspaces/);
    expect(waw).toHaveTextContent('298');
    expect(waw).toHaveTextContent('+6.0% vs previous week');
    const act = await tab(/Activation rate/);
    expect(act).toHaveTextContent('33.6%');
    expect(act).toHaveTextContent('+1.5 pp vs previous week');
    expect(await tab(/Imports \/ week/)).toHaveTextContent('3,390');
    expect(await tab(/Quality Check pass rate/)).toHaveTextContent('78.0%');
    expect(within(await tabs()).getAllByRole('button')).toHaveLength(4);
  });

  it('marks certified metrics and selects the first metric by default', async () => {
    await view();
    const first = await tab(/Weekly active workspaces/);
    expect(first).toHaveAttribute('aria-pressed', 'true');
    expect(within(first).getByText('Certified')).toBeInTheDocument();
    expect(await tab(/Activation rate/)).toHaveAttribute('aria-pressed', 'false');
  });

  it('colours a change by the direction of the metric', async () => {
    mockProduct.metrics[1] = { ...nth(mockProduct.metrics, 1), direction: 'decrease' };
    await view();
    const act = await tab(/Activation rate/);
    expect(within(act).getByText(/\+1\.5 pp/)).toHaveClass('text-bad-ink');
    expect(within(await tab(/Weekly active workspaces/)).getByText(/\+6\.0%/)).toHaveClass(
      'text-good-ink',
    );
  });

  it('selects a metric in the URL, retitles the chart and the panel, and strips the default', async () => {
    const user = userEvent.setup();
    const { router } = await view();
    expect(await screen.findByRole('figure', { name: 'Weekly active workspaces' })).toBeVisible();
    expect(await panel('What moved weekly active workspaces')).toBeVisible();

    await user.click(await tab(/Activation rate/));
    await waitFor(() => {
      expect(router.state.location.search).toEqual({ metric: 'MET-2' });
    });
    expect(await screen.findByRole('figure', { name: 'Activation rate' })).toBeVisible();
    expect(await panel('What moved activation rate')).toBeVisible();
    expect(await tab(/Activation rate/)).toHaveAttribute('aria-pressed', 'true');

    await user.click(await tab(/Weekly active workspaces/));
    await waitFor(() => {
      expect(router.state.location.search).toEqual({});
    });
  });

  it('reads the dashboard and the metric from the URL', async () => {
    await view('/product?dashboard=product-health&metric=MET-4');
    expect(await screen.findByRole('figure', { name: 'Quality Check pass rate' })).toBeVisible();
    expect(await tab(/Quality Check pass rate/)).toHaveAttribute('aria-pressed', 'true');
  });

  it('opens the configured default dashboard when ?dashboard= is absent', async () => {
    const base = nth(mockProduct.dashboards, 0);
    mockProduct.dashboards.push({
      ...base,
      slug: 'growth',
      name: 'Growth',
      cards: [{ kind: 'metric', metric_key: 'MET-4' }],
    });
    mockProduct.defaultSlug = 'growth';
    await open('/product');
    expect(await tab(/Quality Check pass rate/)).toBeVisible();
    expect(within(await tabs()).getAllByRole('button')).toHaveLength(1);
  });

  it('points to the next step when there is no dashboard at all', async () => {
    mockProduct.dashboards.splice(0);
    await open('/product');
    expect(await screen.findByText('There is no dashboard yet')).toBeVisible();
    expect(screen.getByRole('link', { name: 'metric catalog' })).toHaveAttribute(
      'href',
      '/product/catalog',
    );
  });

  it('says so when the dashboard does not exist', async () => {
    await open('/product?dashboard=nope');
    expect(await screen.findByText('This dashboard does not exist.')).toBeVisible();
  });
});

describe('Product analytics Metrics: incomplete bucket', () => {
  it('draws a change on the incomplete final bucket at that bucket, not at the last complete one', async () => {
    const through = '2026-10-19T00:00:00Z';
    const values = mockProduct.values.get('MET-1') ?? [];
    const weekAt = (i: number) => new Date(Date.parse('2026-07-27T00:00:00Z') + i * 604800000);
    const base = nth(mockProduct.annotations, 0);
    mockProduct.annotations = [
      { ...base, id: 'a-complete', at: '2026-10-12T00:00:00Z', label: 'Complete week change' },
      { ...base, id: 'a-partial', at: through, label: 'Partial week change' },
    ];
    server.use(
      http.post('/api/v1/analytics/metrics/:key\\:query', () =>
        HttpResponse.json({
          series: [
            {
              segment: {},
              points: [
                ...values.map((value, i) => ({
                  t: weekAt(i).toISOString(),
                  value,
                  complete: true,
                  units: null,
                })),
                { t: through, value: null, complete: false, units: null },
              ],
            },
          ],
          meta: {
            version: 1,
            format: 'number',
            direction: 'increase',
            freshness: through,
            query_id: 'qid-partial',
            sampled: false,
            deprecated: false,
            definition_changes: [],
          },
        }),
      ),
    );
    await view();
    await waitFor(() => {
      expect(markers()).toHaveLength(2);
    });
    const [complete, partial] = markers();
    const left = (el: HTMLElement | undefined) => Number.parseFloat(el?.style.left ?? 'NaN');
    expect(left(partial)).toBeGreaterThan(left(complete));
  });
});

describe('Product analytics Metrics: annotations (DT6a F1)', () => {
  it('numbers the markers in date order and lists them under the chart', async () => {
    await view();
    await waitFor(() => {
      expect(markers().map((m) => m.textContent)).toEqual(['1', '2', '3', '4']);
    });
    const legend = await screen.findByRole('list', { name: 'Annotations' });
    const items = within(legend).getAllByRole('listitem');
    // The items are flex rows, so the number, the text and the chip have no spaces between them.
    expect(items.map((i) => i.textContent)).toEqual([
      '1Week of Aug 17: Server-side CLI ingestionT-195',
      '2Week of Sep 14: AB-11 concluded: kept controlAB-11',
      '3Week of Sep 28: Faster report generation shippedT-197',
      '4Week of Oct 5: AB-13 startedAB-13',
    ]);
    expect(within(nth(items, 0)).getByRole('link', { name: /T-195/ })).toHaveAttribute(
      'href',
      '/r/T-195',
    );
  });

  it('asks for the annotations of the dashboard namespace and the range', async () => {
    const seen = record();
    await view();
    await waitFor(() => {
      expect(seen.some((s) => s.path === '/api/v1/analytics/annotations')).toBe(true);
    });
    const call = seen.find((s) => s.path === '/api/v1/analytics/annotations');
    expect(call?.search.get('namespace')).toBe('acme');
    expect(call?.search.get('from')).toBe('2026-07-29T00:00:00.000Z');
    expect(call?.search.get('to')).toBe('2026-10-21T00:00:00.000Z');
  });

  it('opens the entity of a marker', async () => {
    const user = userEvent.setup();
    const { router } = await view();
    await waitFor(() => {
      expect(markers()).toHaveLength(4);
    });
    await user.click(nth(markers(), 2));
    await waitFor(() => {
      expect((router.state.location.search as { peek?: string }).peek).toBe('T-197');
    });
  });

  it('keeps a restricted change out of reach', async () => {
    const restricted = nth(mockProduct.annotations, 0);
    mockProduct.annotations[0] = {
      ...restricted,
      label: 'Restricted change',
      restricted: true,
      ref: null,
      source_entity_id: null,
    };
    const user = userEvent.setup();
    const { router } = await view();
    await waitFor(() => {
      expect(markers()).toHaveLength(4);
    });
    const marker = nth(markers(), 0);
    expect(marker).toHaveAttribute('aria-disabled', 'true');
    await user.click(marker);
    expect((router.state.location.search as { peek?: string }).peek).toBeUndefined();
    const legend = await screen.findByRole('list', { name: 'Annotations' });
    expect(within(legend).getAllByRole('listitem')[0]).toHaveTextContent(
      '1Week of Aug 17: Restricted change',
    );
    expect(within(legend).queryByText('T-195')).toBeNull();
  });

  it('draws a version marker where the pinned definition changed', async () => {
    mockProduct.definitionChanges.set('MET-1', [{ at: '2026-09-09T10:00:00Z', version: 2 }]);
    await view();
    const mark = await screen.findByRole('button', { name: 'v2: Definition changed to version 2' });
    expect(mark).toHaveTextContent('v2');
    expect(markers().map((m) => m.textContent)).toEqual(['1', '2', '3', '4']);
  });

  it('still shows the legend and the markers when the series fails', async () => {
    server.use(
      http.post('/api/v1/analytics/metrics/:key\\:query', ({ params }) =>
        String(params.key) === 'MET-1'
          ? problem(503, 'unavailable', 'Unavailable')
          : HttpResponse.json({
              series: [],
              meta: { freshness: '2026-10-19T00:00:00Z', query_id: 'q', sampled: false },
            }),
      ),
    );
    await view();
    expect(await screen.findByRole('alert')).toHaveTextContent(
      "Analytics storage isn't set up on this server",
    );
    await waitFor(() => {
      expect(markers()).toHaveLength(4);
    });
    const legend = await screen.findByRole('list', { name: 'Annotations' });
    expect(within(legend).getAllByRole('listitem')).toHaveLength(4);
  });

  it('still shows the legend and the markers when the series is empty', async () => {
    server.use(
      http.post('/api/v1/analytics/metrics/:key\\:query', () =>
        HttpResponse.json({
          series: [{ segment: {}, points: [] }],
          meta: { freshness: '2026-10-19T00:00:00Z', query_id: 'q', sampled: false },
        }),
      ),
    );
    await view();
    expect(await screen.findByText('No data for this period')).toBeVisible();
    await waitFor(() => {
      expect(markers()).toHaveLength(4);
    });
    expect(await screen.findByRole('list', { name: 'Annotations' })).toBeVisible();
  });
});

describe('Product analytics Metrics: what moved (DT6a F1)', () => {
  const moved = () => panel('What moved activation rate');

  it('names the effect and the pre/post confidence of a readout', async () => {
    await view('/product?metric=MET-2');
    const region = await moved();
    expect(within(region).getByText('Each change is tied to its task or test')).toBeVisible();
    const row = rowOf(await within(region).findByText('Faster report generation shipped'));
    expect(within(row).getByText('+4.2 pp')).toHaveClass('text-good-ink');
    expect(within(row).getByText('pre/post (observational), ±1.6 pp')).toBeVisible();
    expect(within(row).getByRole('link', { name: /T-197/ })).toBeVisible();
  });

  it('says insufficient data, no clear change, flags and the A/B hint', async () => {
    mockProduct.readouts.push(
      readout(802, {
        estimate: 0.008,
        ci_low: -0.004,
        ci_high: 0.02,
        no_clear_change: true,
      }),
      readout(804, {
        status: 'provisional',
        estimate: 0.055,
        ci_low: 0.02,
        ci_high: 0.09,
        flags: ['confounded', 'traffic_mix_changed:country', 'worth_ab_test'],
      }),
      readout(801, { status: 'pending' }),
    );
    mockProduct.readouts = mockProduct.readouts.filter(
      (r, i, all) =>
        // The later readout of an annotation wins over the seed's.
        all.findLastIndex((o) => o.annotation_id === r.annotation_id) === i,
    );
    await view('/product?metric=MET-2');
    const region = await moved();
    const row = async (text: string) => rowOf(await within(region).findByText(text));

    const none = await row('AB-11 concluded: kept control');
    expect(within(none).getByText('+0.8 pp')).toHaveClass('text-fg-2');
    expect(within(none).getByText(/no clear change/)).toBeVisible();

    const flagged = await row('AB-13 started');
    expect(within(flagged).getByText('+5.5 pp')).toBeVisible();
    expect(
      within(flagged).getByText(
        'pre/post (observational), ±3.5 pp, confounded, traffic mix changed, provisional',
      ),
    ).toBeVisible();
    expect(within(flagged).getByRole('link', { name: 'Worth an A/B test' })).toHaveAttribute(
      'href',
      '/ab',
    );

    expect(within(await row('Server-side CLI ingestion')).getByText('pending')).toBeVisible();
  });

  it('says insufficient data when a readout has no numbers', async () => {
    await view('/product?metric=MET-2');
    const row = rowOf(await within(await moved()).findByText('AB-13 started'));
    expect(within(row).getByText('insufficient data')).toBeVisible();
    expect(within(row).queryByText(/pp/)).toBeNull();
  });

  it('shows "Restricted change" without numbers', async () => {
    mockProduct.annotations[2] = {
      ...nth(mockProduct.annotations, 2),
      label: 'Restricted change',
      restricted: true,
      ref: null,
    };
    await view('/product?metric=MET-2');
    const row = rowOf(await within(await moved()).findByText('Restricted change'));
    expect(within(row).queryByText('+4.2 pp')).toBeNull();
    expect(within(row).queryByText(/pre\/post/)).toBeNull();
    expect(within(row).queryByRole('link')).toBeNull();
  });

  it('hides the panel when readouts are off (409) and keeps the markers', async () => {
    server.use(
      http.post('/api/v1/analytics/impact\\:query', () =>
        problem(409, 'conflict', 'Readouts are off', { reason: 'readouts_disabled' }),
      ),
    );
    const seen = record();
    await view('/product?metric=MET-2');
    await waitFor(() => {
      expect(seen.some((s) => s.path === '/api/v1/analytics/impact:query')).toBe(true);
    });
    await waitFor(() => {
      expect(markers()).toHaveLength(4);
    });
    expect(screen.queryByRole('region', { name: /What moved/ })).toBeNull();
    expect(screen.queryByText('Each change is tied to its task or test')).toBeNull();
  });

  it('asks for the readouts of the selected metric and range', async () => {
    const seen = record();
    await view('/product?metric=MET-2&range=26');
    await waitFor(() => {
      expect(
        seen.some((s) => s.path === '/api/v1/analytics/impact:query' && s.body !== undefined),
      ).toBe(true);
    });
    const call = seen.find((s) => s.path === '/api/v1/analytics/impact:query');
    expect(call?.body).toEqual({
      metric_key: 'MET-2',
      namespace: 'acme',
      from: '2026-04-22T00:00:00.000Z',
      to: '2026-10-21T00:00:00.000Z',
    });
  });
});

describe('Product analytics Metrics: view bar controls (DT6a F1)', () => {
  it('changes the range and keeps the default out of the URL', async () => {
    const user = userEvent.setup();
    const seen = record();
    const { router } = await view('/product?metric=MET-2');
    const group = await screen.findByRole('group', { name: 'Range' });
    expect(within(group).getByRole('button', { name: '12w' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    await user.click(within(group).getByRole('button', { name: '26w' }));
    await waitFor(() => {
      expect(router.state.location.search).toEqual({ metric: 'MET-2', range: 26 });
    });
    await waitFor(() => {
      expect(lastBody(chartCalls(seen, 'MET-2'))).toMatchObject({ range: { last: '26w' } });
    });
    await user.click(within(group).getByRole('button', { name: '12w' }));
    await waitFor(() => {
      expect(router.state.location.search).toEqual({ metric: 'MET-2' });
    });
  });

  it('changes the granularity from the metric’s own', async () => {
    const user = userEvent.setup();
    const seen = record();
    const { router } = await view('/product?metric=MET-2');
    const group = await screen.findByRole('group', { name: 'Granularity' });
    expect(within(group).getByRole('button', { name: 'Week' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    await waitFor(() => {
      expect(lastBody(chartCalls(seen, 'MET-2'))).toMatchObject({ grain: 'week' });
    });
    await user.click(within(group).getByRole('button', { name: 'Day' }));
    await waitFor(() => {
      expect(router.state.location.search).toEqual({ metric: 'MET-2', grain: 'day' });
    });
    await waitFor(() => {
      expect(lastBody(chartCalls(seen, 'MET-2'))).toMatchObject({ grain: 'day' });
    });
    await user.click(within(group).getByRole('button', { name: 'Week' }));
    await waitFor(() => {
      expect(router.state.location.search).toEqual({ metric: 'MET-2' });
    });
  });

  it('splits by a dimension from the catalog', async () => {
    const user = userEvent.setup();
    const seen = record();
    const { router } = await view('/product?metric=MET-2');
    await user.click(await screen.findByRole('button', { name: /Segment: None/ }));
    await user.click(await screen.findByRole('menuitemradio', { name: 'country' }));
    await waitFor(() => {
      expect(router.state.location.search).toEqual({ metric: 'MET-2', segment: 'country' });
    });
    await waitFor(() => {
      expect(lastBody(chartCalls(seen, 'MET-2'))).toMatchObject({ segments: ['country'] });
    });
    expect(await screen.findByRole('button', { name: /Segment: country/ })).toBeVisible();
  });

  it('draws a segmented answer as several series', async () => {
    server.use(
      http.post('/api/v1/analytics/metrics/:key\\:query', async ({ request }) => {
        const body = (await request.json()) as { range: { last: string }; segments?: string[] };
        const point = (i: number, v: number) => ({
          t: new Date(Date.UTC(2026, 8, 7 + 7 * i)).toISOString(),
          value: v,
          complete: true,
          units: null,
        });
        const wide = body.segments !== undefined;
        return HttpResponse.json({
          series: wide
            ? [
                { segment: { country: 'DE' }, points: [point(0, 0.2), point(1, 0.3)] },
                { segment: { country: 'US' }, points: [point(0, 0.25), point(1, 0.35)] },
              ]
            : [{ segment: {}, points: [point(0, 0.2), point(1, 0.3)] }],
          meta: {
            freshness: '2026-10-19T00:00:00Z',
            query_id: 'q',
            sampled: false,
            format: 'percent',
          },
        });
      }),
    );
    await view('/product?metric=MET-2&segment=country');
    await waitFor(() => {
      expect(
        within(screen.getByRole('figure', { name: 'Activation rate' }))
          .getAllByRole('listitem')
          .map((i) => i.textContent),
      ).toEqual(['DE', 'US']);
    });
  });

  it('compares with the previous period', async () => {
    const user = userEvent.setup();
    const seen = record();
    const { router } = await view('/product?metric=MET-2');
    const toggle = await screen.findByRole('button', { name: 'Compare' });
    expect(toggle).toHaveAttribute('aria-pressed', 'false');
    await user.click(toggle);
    await waitFor(() => {
      expect(router.state.location.search).toEqual({ metric: 'MET-2', compare: 'previous_period' });
    });
    await waitFor(() => {
      expect(lastBody(chartCalls(seen, 'MET-2'))).toMatchObject({ compare: 'previous_period' });
    });
    const figure = await screen.findByRole('figure', { name: 'Activation rate' });
    await waitFor(() => {
      expect(within(figure).getByText('Previous period')).toBeVisible();
    });
    expect(toggle).toHaveAttribute('aria-pressed', 'true');
    await user.click(toggle);
    await waitFor(() => {
      expect(router.state.location.search).toEqual({ metric: 'MET-2' });
    });
  });

  it('sends the same range to the series, the annotations and the readouts', async () => {
    const seen = record();
    await view('/product?metric=MET-2&range=26');
    await waitFor(() => {
      expect(lastBody(chartCalls(seen, 'MET-2'))).toMatchObject({
        range: { last: '26w' },
        grain: 'week',
      });
      expect(
        seen.filter((s) => s.path === '/api/v1/analytics/impact:query' && s.body !== undefined),
      ).toHaveLength(1);
    });
    const from = '2026-04-22T00:00:00.000Z';
    expect(seen.find((s) => s.path === '/api/v1/analytics/annotations')?.search.get('from')).toBe(
      from,
    );
    expect(seen.find((s) => s.path === '/api/v1/analytics/impact:query')?.body).toMatchObject({
      from,
    });
  });
});

describe('Product analytics Metrics: frame (DT6a F1)', () => {
  it('names the dashboard namespace when a member cannot list the properties', async () => {
    await view('/product', { user: 1 });
    await waitFor(() => {
      expect(screen.getByText(/replaces Amplitude and PostHog/).textContent).toBe(
        'acme · replaces Amplitude and PostHog',
      );
    });
  });

  it('names the app properties for an admin', async () => {
    mockWeb.admin = mockWeb.admin.filter((p) => p.slug !== 'acme-cli');
    await view('/product');
    await waitFor(() => {
      expect(screen.getByText(/replaces Amplitude and PostHog/).textContent).toBe(
        'acme-app · replaces Amplitude and PostHog',
      );
    });
  });

  it('has no axe violations', async () => {
    const { container } = await view('/product?metric=MET-2');
    await panel('What moved activation rate');
    await waitFor(() => {
      expect(markers()).toHaveLength(4);
    });
    await act(async () => {
      await Promise.resolve();
    });
    expect(await runAxe(container)).toEqual([]);
  });
});
