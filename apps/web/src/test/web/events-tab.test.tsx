/**
 * The Events tab with data (DT5b B3, B2 live stream, B6 CSV): the merged event rows, the goal
 * marker, "Where this data goes", the live drawer and the CSV file. Fictional data only.
 */
import type { EventsTab, LiveEvent } from '@wrapt/api-client/platform';
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { mockWeb } from '@/mocks/web-analytics';
import { runAxe } from '../axe';
import { open, server, setupWebWorld } from './harness';

const downloads = vi.hoisted(() => ({ files: [] as { blob: Blob; name: string }[] }));
vi.mock('@/shell/download', () => ({
  downloadBlob: (blob: Blob, name: string) => {
    downloads.files.push({ blob, name });
  },
}));

const modules = vi.hoisted(() => ({ enabled: new Set<string>() }));
vi.mock('@/shell/module-hook', () => ({
  useModuleEnabled: (id: string) => modules.enabled.has(id),
}));

setupWebWorld();

const EVENTS = '/api/v1/web/properties/:property/events';
const LIVE = '/api/v1/web/properties/:property/live';

const SEEN = '2026-10-27T10:00:00Z';
const fixture = (): EventsTab => ({
  property: 'acme-site',
  events: [
    {
      name: '$pageview',
      title: '$pageview',
      kind: 'auto',
      description: '',
      match: null,
      count_7d: 12480,
      first_seen: SEEN,
      last_seen: SEEN,
      goals: [],
    },
    {
      name: 'signup_completed',
      title: 'signup_completed',
      kind: 'custom',
      description: 'A visitor finished the signup form',
      match: null,
      count_7d: 180,
      first_seen: SEEN,
      last_seen: SEEN,
      goals: ['signed_up_team'],
    },
    {
      name: 'pricing_billing_toggle',
      title: 'Pricing billing toggle',
      kind: 'virtual',
      description: '',
      match: {
        event: '$click',
        rules: [
          { field: 'data_track', op: 'eq', value: 'billing-toggle' },
          { field: 'path', op: 'eq', value: '/pricing' },
        ],
      },
      count_7d: 0,
      first_seen: null,
      last_seen: null,
      goals: [],
    },
  ],
  goals: [
    {
      slug: 'signed_up_team',
      name: 'Signed up on Team',
      kind: 'event',
      match: { event: 'signup_completed', filters: [] },
      sessions_7d: 64,
      metrics: [
        {
          key: 'MET-3',
          title: 'Signed up on Team',
          unit: 'session',
          version: 1,
          usages: [
            {
              entity_type: 'experiment',
              key: 'AB-14',
              kind: 'about',
              title: 'Pricing page: annual billing as the default',
            },
            { entity_type: 'loop', key: 'L-2', kind: 'uses', title: 'Weekly growth digest' },
          ],
        },
      ],
    },
  ],
});

function serve(edit: (e: EventsTab) => void = () => undefined) {
  server.use(
    http.get(EVENTS, () => {
      const body = fixture();
      edit(body);
      return HttpResponse.json(body);
    }),
  );
}

const eventsPanel = () => screen.findByRole('region', { name: 'Events' });
const cells = (row: HTMLElement) =>
  within(row)
    .getAllByRole('cell')
    .map((c) => c.textContent);

afterEach(() => {
  modules.enabled = new Set();
});

describe('Events request failures', () => {
  it('shows an error with Retry on a failed request, never "No events yet"', async () => {
    let calls = 0;
    server.use(
      http.get(EVENTS, () => {
        calls += 1;
        if (calls === 1) {
          return HttpResponse.json(
            { type: 'about:blank', title: 'Internal error', status: 500 },
            { status: 500 },
          );
        }
        return HttpResponse.json(fixture());
      }),
    );
    await open('/web?tab=events');
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent(/events/i);
    expect(screen.queryByText('No events yet')).toBeNull();
    await userEvent.click(within(alert).getByRole('button', { name: 'Retry' }));
    expect(await screen.findByText('signup_completed')).toBeVisible();
    expect(screen.queryByRole('alert')).toBeNull();
    expect(calls).toBeGreaterThanOrEqual(2);
  });

  it('still shows the empty state for a successful empty response', async () => {
    serve((e) => {
      e.events = [];
      e.goals = [];
    });
    await open('/web?tab=events');
    expect(await screen.findByText('No events yet')).toBeVisible();
    expect(screen.queryByRole('alert')).toBeNull();
  });
});

describe('Events rows (B3)', () => {
  it('lists seen and virtual events with kind pills, Fires on and the 7-day count', async () => {
    serve();
    await open('/web?tab=events');
    const panel = within(await eventsPanel());
    await panel.findByText('$pageview');
    const rows = panel.getAllByRole('row').slice(1);
    expect(rows.map(cells)).toEqual([
      ['$pageview', 'auto', '–', '12,480'],
      ['signup_completed', 'custom', 'A visitor finished the signup form', '180'],
      [
        'pricing_billing_toggle',
        'virtual',
        'Click on [data-track=billing-toggle] on /pricing',
        '–',
      ],
    ]);
    expect(screen.getByRole('button', { name: /^Events\s*3$/ })).toBeVisible();
  });

  it('shows a seen event that is also a goal once, with the goal marker', async () => {
    serve();
    await open('/web?tab=events');
    const panel = within(await eventsPanel());
    await panel.findByText('signup_completed');
    expect(panel.getAllByText('signup_completed')).toHaveLength(1);
    expect(panel.getByLabelText('Goal: Signed up on Team')).toBeVisible();
  });

  it('puts the virtual event title in a tooltip and opens only virtual events for editing', async () => {
    const user = userEvent.setup();
    serve();
    await open('/web?tab=events');
    const panel = within(await eventsPanel());
    expect(await panel.findByText('pricing_billing_toggle')).toHaveAttribute(
      'title',
      'Pricing billing toggle',
    );
    await user.click(panel.getByText('$pageview'));
    expect(screen.queryByRole('dialog')).toBeNull();
    await user.click(panel.getByRole('button', { name: 'pricing_billing_toggle' }));
    expect(await screen.findByRole('dialog')).toBeVisible();
  });

  it('adds the 7-day session count to the Goals panel', async () => {
    serve();
    await open('/web?tab=events');
    const goals = within(await screen.findByRole('region', { name: 'Goals' }));
    const item = (await goals.findByText('Signed up on Team')).closest('li');
    expect(item?.textContent).toContain('64 sessions');
  });
});

describe('Where this data goes (B3)', () => {
  it('lists a metric used by an experiment with its chip and names, never raw ids', async () => {
    serve();
    await open('/web?tab=events');
    const panel = within(await screen.findByRole('region', { name: 'Where this data goes' }));
    const row = (await panel.findByText(/Experiment metrics:/)).closest('div');
    expect(row?.textContent).toContain('Experiment metrics: Signed up on Team feeds');
    expect(row?.textContent).toContain('AB-14');
    expect(row?.textContent).toContain('Pricing page: annual billing as the default');
    const other = panel.getByText(/is used by/).closest('div');
    expect(other?.textContent).toContain('"Signed up on Team" is used by');
    expect(other?.textContent).toContain('L-2');
    expect(panel.getByText(/web\.query\(\)/)).toBeVisible();
    expect(panel.queryByText(/signals on CRM cards/)).toBeNull();
    expect(panel.queryByText(/hand off to product analytics/)).toBeNull();
    expect(panel.queryByText(/Stripe customers/)).toBeNull();
  });

  it('omits a goal whose metric has no visible usage', async () => {
    serve((e) => {
      for (const g of e.goals) for (const m of g.metrics) m.usages = [];
    });
    await open('/web?tab=events');
    const panel = within(await screen.findByRole('region', { name: 'Where this data goes' }));
    await panel.findByText(/web\.query\(\)/);
    expect(panel.queryByText(/Experiment metrics/)).toBeNull();
    expect(panel.queryByText(/is used by/)).toBeNull();
  });

  it('adds module rows only when those modules are enabled', async () => {
    serve();
    modules.enabled = new Set(['product']);
    const view = await open('/web?tab=events');
    let panel = within(await screen.findByRole('region', { name: 'Where this data goes' }));
    expect(await panel.findByText(/hand off to product analytics/)).toBeVisible();
    expect(panel.queryByText(/Stripe customers/)).toBeNull();
    view.unmount();
    modules.enabled = new Set(['revenue']);
    await open('/web?tab=events');
    panel = within(await screen.findByRole('region', { name: 'Where this data goes' }));
    expect(
      await panel.findByText('Paid signups are matched to Stripe customers in Revenue'),
    ).toBeVisible();
    expect(panel.queryByText(/hand off to product analytics/)).toBeNull();
  });

  it('shows the empty line when there is nothing to feed', async () => {
    serve((e) => {
      e.events = [];
      e.goals = [];
    });
    await open('/web?tab=events');
    const panel = within(await screen.findByRole('region', { name: 'Where this data goes' }));
    expect(await panel.findByText('Nothing uses these events yet.')).toBeVisible();
    expect(panel.queryByText(/web\.query\(\)/)).toBeNull();
  });
});

describe('Events CSV (B6)', () => {
  it('downloads the table rows', async () => {
    const user = userEvent.setup();
    downloads.files.length = 0;
    serve();
    await open('/web?tab=events');
    const panel = within(await eventsPanel());
    await panel.findByText('$pageview');
    await user.click(panel.getByRole('button', { name: 'Download Events as CSV' }));
    const file = downloads.files[0];
    expect(file?.name).toBe('events-acme-site.csv');
    const lines = ((await file?.blob.text()) ?? '').trim().split('\r\n');
    expect(lines).toEqual([
      'Event,Kind,Fires on,Last 7 days',
      '$pageview,auto,,12480',
      'signup_completed,custom,A visitor finished the signup form,180',
      'pricing_billing_toggle,virtual,Click on [data-track=billing-toggle] on /pricing,',
    ]);
  });
});

let seq = 0;
const live = (event: string, path: string, over: Partial<LiveEvent> = {}): LiveEvent => ({
  uuid: `00000000-0000-7000-8000-${String(++seq).padStart(12, '0')}`,
  timestamp: '2026-10-28T09:30:00Z',
  event,
  path,
  country: 'DE',
  device_type: 'desktop',
  referrer_domain: 'search.example',
  ...over,
});

describe('Live stream drawer (B2, WEB-FR-54)', () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  function serveLive(batches: LiveEvent[][], afters: (string | null)[] = []) {
    let n = 0;
    server.use(
      http.get(LIVE, ({ request }) => {
        afters.push(new URL(request.url).searchParams.get('after'));
        const events = batches[Math.min(n, batches.length - 1)] ?? [];
        const cursor = `c${String(n)}`;
        n += 1;
        return HttpResponse.json({
          property: 'acme-site',
          now: 3,
          top_page: null,
          events,
          cursor,
          freshness: '2026-10-28T09:30:00Z',
        });
      }),
    );
  }

  it('opens, lists the events newest first, polls with the cursor and prepends', async () => {
    const afters: (string | null)[] = [];
    serve();
    serveLive(
      [
        [live('$pageview', '/pricing'), live('signup_started', '/signup')],
        [live('$click', '/docs')],
      ],
      afters,
    );
    vi.useFakeTimers({ shouldAdvanceTime: true });
    await open('/web?tab=events');
    const panel = within(await eventsPanel());
    await panel.findByText('$pageview');
    await act(async () => {
      panel.getByRole('button', { name: 'Live' }).click();
      await Promise.resolve();
    });
    const drawer = within(await screen.findByRole('dialog', { name: 'Live events' }));
    await drawer.findByText('/pricing');
    const paths = () =>
      drawer
        .getAllByRole('row')
        .slice(1)
        .map((r) => cells(r)[2]);
    expect(paths()).toEqual(['/pricing', '/signup']);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10_500);
    });
    await waitFor(() => {
      expect(paths()).toEqual(['/docs', '/pricing', '/signup']);
    });
    expect(afters.at(0)).toBeNull();
    expect(afters.at(-1)).toBe('c0');
  });

  it('filters by event name and shows ids only when present', async () => {
    const user = userEvent.setup();
    serve();
    serveLive([
      [
        live('$pageview', '/pricing'),
        live('signup_started', '/signup', { visitor_id: 'v_example_1' }),
      ],
    ]);
    await open('/web?tab=events');
    const panel = within(await eventsPanel());
    await panel.findByText('$pageview');
    await user.click(panel.getByRole('button', { name: 'Live' }));
    const drawer = within(await screen.findByRole('dialog', { name: 'Live events' }));
    await drawer.findByText('/signup');
    expect(drawer.getByText('v_example_1')).toBeVisible();
    expect(drawer.getAllByText(/^v_example/)).toHaveLength(1);
    await user.click(drawer.getByRole('combobox', { name: 'Event' }));
    await user.click(await screen.findByRole('option', { name: 'signup_started' }));
    expect(drawer.queryByText('/pricing')).toBeNull();
    expect(drawer.getByText('/signup')).toBeVisible();
  });
});

describe('accessibility', () => {
  it('has no axe violations on the Events tab, light and dark, and with the drawer open', async () => {
    const user = userEvent.setup();
    serve();
    server.use(
      http.get(LIVE, () =>
        HttpResponse.json({
          property: 'acme-site',
          now: 1,
          top_page: null,
          events: [live('$pageview', '/pricing')],
          cursor: 'c',
          freshness: '2026-10-28T09:30:00Z',
        }),
      ),
    );
    await open('/web?tab=events');
    const panel = within(await eventsPanel());
    await panel.findByText('$pageview');
    for (const theme of ['light', 'dark']) {
      document.documentElement.setAttribute('data-theme', theme);
      expect(await runAxe(document.body)).toEqual([]);
    }
    await user.click(panel.getByRole('button', { name: 'Live' }));
    await screen.findByRole('dialog', { name: 'Live events' });
    expect(await runAxe(document.body)).toEqual([]);
    document.documentElement.removeAttribute('data-theme');
    expect(mockWeb.properties.length).toBeGreaterThan(0);
  });
});
