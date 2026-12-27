import { fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, describe, expect, it } from 'vitest';
import { problem } from '@/mocks/http';
import { mockProduct } from '@/mocks/product-analytics';
import { runAxe } from '../axe';
import { open, server, setupProductWorld, writesTo } from './harness';

setupProductWorld();

afterEach(() => {
  server.events.removeAllListeners();
});

const id = (n: number) => `00000000-0000-7000-8000-${String(n).padStart(12, '0')}`;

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

const impactCalls = (seen: Seen[]) => seen.filter((s) => s.path.endsWith('/impact:query'));
const listCalls = (seen: Seen[]) =>
  seen.filter((s) => s.method === 'GET' && s.path === '/api/v1/analytics/annotations');

const table = async () => within(await screen.findByRole('region', { name: 'Changes' }));
const bodyRows = async () => (await table()).getAllByRole('row').slice(1);
const rowOf = async (text: string): Promise<HTMLElement> => {
  const found = await screen.findByText(text);
  const row = found.closest('tr');
  if (!row) throw new Error(`no row with ${text}`);
  return row;
};
const cells = (row: HTMLElement) =>
  within(row)
    .getAllByRole('cell')
    .map((c) => c.textContent);

async function pick(
  user: ReturnType<typeof userEvent.setup>,
  name: string,
  option: string,
  scope: Pick<typeof screen, 'getByRole'> = screen,
) {
  await user.click(scope.getByRole('combobox', { name }));
  await user.click(await screen.findByRole('option', { name: option }));
}

const drawer = () => screen.findByRole('dialog');
const block = async (metric: string) =>
  within(await within(await drawer()).findByRole('group', { name: metric }));

const READOUT = id(803);
const TOM = 1;

describe('Product analytics Changes: the table (DT6a H1)', () => {
  it('lists annotations newest first with kind, chips, namespace and source names', async () => {
    await open('/product/changes');
    const t = await table();
    await waitFor(() => {
      expect(t.getAllByRole('row')).toHaveLength(5);
    });
    expect(t.getAllByRole('columnheader').map((h) => h.textContent)).toEqual([
      'Date',
      'Kind',
      'Change',
      'Namespace',
      'Source',
    ]);
    const rows = await bodyRows();
    expect(cells(rows[0] as HTMLElement)[2]).toContain('AB-13 started');
    expect(cells(rows[1] as HTMLElement)[2]).toContain('Faster report generation shipped');
    expect(cells(rows[3] as HTMLElement)[2]).toContain('Server-side CLI ingestion');

    // An automatic row: the date alone, the kind, a task chip, the origin.
    const auto = await rowOf('Faster report generation shipped');
    expect(cells(auto)[0]).toBe('Sep 28, 2026');
    expect(cells(auto)[1]).toBe('release');
    expect(cells(auto)[3]).toBe('acme');
    expect(cells(auto)[4]).toBe('Automatic · task');
    expect(within(auto).getByRole('link', { name: /T-197/ })).toBeVisible();

    // A manual row: the time too, and the creator by name, never by id.
    const manual = await rowOf('AB-13 started');
    expect(cells(manual)[0]).toBe('Oct 5, 2026 · 00:00 UTC');
    await waitFor(() => {
      expect(cells(manual)[4]).toBe('Manual · Maya Lind');
    });
    expect(within(manual).getByRole('link', { name: /AB-13/ })).toBeVisible();
    expect(manual.textContent).not.toContain('0192f3a0');
  });

  it('says "All" for a change in every namespace', async () => {
    const first = mockProduct.annotations[0];
    if (!first) throw new Error('no annotation');
    delete first.namespace;
    await open('/product/changes');
    const row = await rowOf('Server-side CLI ingestion');
    expect(cells(row)[3]).toBe('All');
  });

  it('shows "Restricted change" with no chip', async () => {
    const restricted = mockProduct.annotations[2];
    if (!restricted) throw new Error('no annotation');
    mockProduct.annotations[2] = {
      ...restricted,
      label: 'Restricted change',
      restricted: true,
      ref: null,
    };
    await open('/product/changes');
    const row = await rowOf('Restricted change');
    expect(within(row).queryByRole('link')).toBeNull();
  });

  it('passes the kind and the namespace to the request and keeps them in the URL', async () => {
    const user = userEvent.setup();
    const seen = record();
    const { router } = await open('/product/changes');
    await rowOf('AB-13 started');
    expect(listCalls(seen)[0]?.search.get('kind')).toBeNull();

    await pick(user, 'Kind', 'Release');
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ kind: 'release' });
    });
    await waitFor(() => {
      expect(listCalls(seen).some((s) => s.search.get('kind') === 'release')).toBe(true);
    });
    await waitFor(() => {
      expect(screen.queryByText('AB-13 started')).toBeNull();
    });
    expect(screen.getByText('Faster report generation shipped')).toBeVisible();

    await pick(user, 'Namespace', 'acme');
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ kind: 'release', namespace: 'acme' });
    });
    await waitFor(() => {
      expect(listCalls(seen).some((s) => s.search.get('namespace') === 'acme')).toBe(true);
    });

    // "All" returns to the defaults, which leave the URL.
    await pick(user, 'Kind', 'All kinds');
    await pick(user, 'Namespace', 'All namespaces');
    await waitFor(() => {
      expect(router.state.location.search).toEqual({});
    });
  });

  it('reads the filters from the URL', async () => {
    const seen = record();
    await open('/product/changes?kind=experiment&namespace=acme');
    await rowOf('AB-13 started');
    expect(screen.queryByText('Faster report generation shipped')).toBeNull();
    expect(
      listCalls(seen).some(
        (s) => s.search.get('kind') === 'experiment' && s.search.get('namespace') === 'acme',
      ),
    ).toBe(true);
  });

  it('asks for newest first and loads the next page with the cursor behind "Load more"', async () => {
    const user = userEvent.setup();
    const seen = record();
    const page = (n: number) => ({
      id: id(2000 + n),
      kind: 'release',
      at: new Date(Date.UTC(2026, 0, 31 - n)).toISOString(),
      scope: {},
      label: `Release ${String(n)}`,
      source: 'auto',
      origin: 'app_version',
      created_at: '2026-10-20T09:00:00Z',
      restricted: false,
    });
    server.use(
      http.get('/api/v1/analytics/annotations', ({ request }) => {
        const cursor = new URL(request.url).searchParams.get('cursor');
        const n = cursor ? Number(cursor.slice(1)) + 1 : 0;
        // Endless pages of one change, newest first.
        return HttpResponse.json({ items: [page(n)], next_cursor: `c${String(n)}` });
      }),
    );
    await open('/product/changes');
    const more = await screen.findByRole('button', { name: 'Load more' });
    // No prefetching: one request, newest first, no cursor.
    expect(listCalls(seen)).toHaveLength(1);
    expect(listCalls(seen)[0]?.search.get('order')).toBe('desc');
    expect(listCalls(seen)[0]?.search.has('cursor')).toBe(false);
    await screen.findByText('Release 0');

    await user.click(more);
    await waitFor(() => {
      expect(listCalls(seen)).toHaveLength(2);
    });
    expect(listCalls(seen)[1]?.search.get('cursor')).toBe('c0');
    expect(listCalls(seen)[1]?.search.get('order')).toBe('desc');
    await screen.findByText('Release 1');
    const rows = await bodyRows();
    expect(cells(rows[0] as HTMLElement)[2]).toContain('Release 0');
    expect(cells(rows[1] as HTMLElement)[2]).toContain('Release 1');
  });

  it('has no "Load more" on the last page', async () => {
    await open('/product/changes');
    await rowOf('AB-13 started');
    expect(screen.queryByRole('button', { name: 'Load more' })).toBeNull();
  });

  it('says so when there are no changes', async () => {
    mockProduct.annotations.splice(0);
    await open('/product/changes');
    expect(await screen.findByText('No changes match.')).toBeVisible();
  });

  it('has no axe violations', async () => {
    const { container } = await open('/product/changes');
    await rowOf('AB-13 started');
    expect(await runAxe(container)).toEqual([]);
  });
});

describe('Product analytics Changes: New annotation (DT6a H1)', () => {
  async function fill(user: ReturnType<typeof userEvent.setup>, label: string) {
    await user.click(await screen.findByRole('button', { name: 'New annotation' }));
    const dialog = await screen.findByRole('dialog', { name: 'New annotation' });
    await user.type(within(dialog).getByRole('textbox', { name: 'Label' }), label);
    return dialog;
  }

  it('creates a manual annotation: the POST body, the idempotency key, the row', async () => {
    const user = userEvent.setup();
    await open('/product/changes');
    const dialog = await fill(user, 'Pricing page redesign');
    await pick(user, 'Kind', 'Campaign', within(dialog));
    fireEvent.change(within(dialog).getByLabelText('Date (UTC)'), {
      target: { value: '2026-10-14' },
    });
    fireEvent.change(within(dialog).getByLabelText('Time (UTC)'), { target: { value: '10:30' } });
    await user.type(within(dialog).getByRole('textbox', { name: 'Ref' }), 'T-199');
    await user.click(within(dialog).getByRole('button', { name: 'Create' }));

    await waitFor(() => {
      expect(writesTo('/analytics/annotations')).toHaveLength(1);
    });
    const write = writesTo('/analytics/annotations')[0];
    expect(write?.body).toEqual({
      kind: 'campaign',
      at: '2026-10-14T10:30:00.000Z',
      namespace: 'acme',
      ref: 'T-199',
      label: 'Pricing page redesign',
    });
    expect(write?.idempotencyKey).toMatch(/\S{8,}/);

    expect(await screen.findByText('Pricing page redesign')).toBeVisible();
    expect(screen.queryByRole('dialog')).toBeNull();
    const row = await rowOf('Pricing page redesign');
    expect(cells(row)[0]).toBe('Oct 14, 2026 · 10:30 UTC');
    expect(cells(row)[1]).toBe('campaign');
    await waitFor(async () => {
      expect(cells(await rowOf('Pricing page redesign'))[4]).toBe('Manual · Maya Lind');
    });
  });

  it('sends the end when one is given and leaves the namespace out for "all"', async () => {
    const user = userEvent.setup();
    await open('/product/changes');
    const dialog = await fill(user, 'Outage');
    await pick(user, 'Kind', 'Incident', within(dialog));
    fireEvent.change(within(dialog).getByLabelText('Date (UTC)'), {
      target: { value: '2026-10-14' },
    });
    fireEvent.change(within(dialog).getByLabelText('Time (UTC)'), { target: { value: '08:00' } });
    fireEvent.change(within(dialog).getByLabelText('End date (UTC)'), {
      target: { value: '2026-10-14' },
    });
    fireEvent.change(within(dialog).getByLabelText('End time (UTC)'), {
      target: { value: '09:15' },
    });
    await user.clear(within(dialog).getByRole('textbox', { name: 'Namespace' }));
    await user.click(within(dialog).getByRole('button', { name: 'Create' }));
    await waitFor(() => {
      expect(writesTo('/analytics/annotations')).toHaveLength(1);
    });
    expect(writesTo('/analytics/annotations')[0]?.body).toEqual({
      kind: 'incident',
      at: '2026-10-14T08:00:00.000Z',
      ends_at: '2026-10-14T09:15:00.000Z',
      label: 'Outage',
    });
  });

  it('checks the label and the end before it sends anything', async () => {
    const user = userEvent.setup();
    await open('/product/changes');
    await user.click(await screen.findByRole('button', { name: 'New annotation' }));
    const dialog = await screen.findByRole('dialog', { name: 'New annotation' });
    await user.click(within(dialog).getByRole('button', { name: 'Create' }));
    expect(await within(dialog).findByText('Use 1 to 200 characters.')).toBeVisible();

    await user.type(within(dialog).getByRole('textbox', { name: 'Label' }), 'x');
    fireEvent.change(within(dialog).getByLabelText('Date (UTC)'), {
      target: { value: '2026-10-14' },
    });
    fireEvent.change(within(dialog).getByLabelText('End date (UTC)'), {
      target: { value: '2026-10-13' },
    });
    await user.click(within(dialog).getByRole('button', { name: 'Create' }));
    expect(await within(dialog).findByText('The end must be after the start.')).toBeVisible();
    expect(writesTo('/analytics/annotations')).toHaveLength(0);
  });

  it("shows the server's field errors under the fields and keeps the dialog", async () => {
    const user = userEvent.setup();
    server.use(
      http.post('/api/v1/analytics/annotations', () =>
        problem(422, 'validation_failed', 'Invalid body', {
          errors: [{ pointer: '/ref', code: 'invalid', message: 'Use a task key or a URL.' }],
        }),
      ),
    );
    await open('/product/changes');
    const dialog = await fill(user, 'Something');
    await user.type(within(dialog).getByRole('textbox', { name: 'Ref' }), 'nope nope');
    await user.click(within(dialog).getByRole('button', { name: 'Create' }));
    const message = await within(dialog).findByText('Use a task key or a URL.');
    expect(message).toBeVisible();
    expect(message.id).toBe(
      within(dialog).getByRole('textbox', { name: 'Ref' }).getAttribute('aria-describedby'),
    );
    expect(screen.getByRole('dialog', { name: 'New annotation' })).toBeVisible();
  });

  it('is there for members and not for guests', async () => {
    await open('/product/changes', { user: TOM });
    expect(await screen.findByRole('button', { name: 'New annotation' })).toBeVisible();
  });

  it('is not offered to a guest', async () => {
    await open('/product/changes', { user: 2 });
    await screen.findByRole('region', { name: 'Changes' });
    expect(screen.queryByRole('button', { name: 'New annotation' })).toBeNull();
  });

  it('has no axe violations in the dialog', async () => {
    const user = userEvent.setup();
    await open('/product/changes');
    await user.click(await screen.findByRole('button', { name: 'New annotation' }));
    await screen.findByRole('dialog', { name: 'New annotation' });
    expect(await runAxe(document.body)).toEqual([]);
  });
});

describe('Product analytics Changes: the drawer (DT6a H1)', () => {
  it('opens from a row, puts the id in the URL and shows the details by name', async () => {
    const user = userEvent.setup();
    const { router } = await open('/product/changes');
    await user.click(await screen.findByText('Faster report generation shipped'));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ annotation: READOUT });
    });
    const d = within(await drawer());
    expect(
      await d.findByRole('heading', { name: 'Faster report generation shipped' }),
    ).toBeVisible();
    expect(d.getByText('release')).toBeVisible();
    expect(d.getByText('Sep 28, 2026')).toBeVisible();
    expect(d.getByText('acme')).toBeVisible();
    expect(d.getByText('Automatic · task')).toBeVisible();
    expect(d.getByRole('link', { name: /T-197/ })).toBeVisible();
    // Closing returns to the table.
    await user.click(d.getByRole('button', { name: 'Close' }));
    await waitFor(() => {
      expect(router.state.location.search).toEqual({});
    });
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('opens from the URL, also for a change that no loaded page holds', async () => {
    await open(`/product/changes?annotation=${id(801)}`);
    expect(await screen.findByRole('heading', { name: 'Server-side CLI ingestion' })).toBeVisible();
  });

  it('shows the scope and the end of a change', async () => {
    const item = mockProduct.annotations[3];
    if (!item) throw new Error('no annotation');
    mockProduct.annotations[3] = {
      ...item,
      ends_at: '2026-10-12T09:00:00Z',
      scope: { properties: ['acme-app'], events: ['source_linked'], paths: ['/pricing/*'] },
    };
    await open(`/product/changes?annotation=${item.id}`);
    const d = within(await drawer());
    expect(await d.findByText('Oct 5, 2026 · 00:00 UTC to Oct 12, 2026 · 09:00 UTC')).toBeVisible();
    expect(d.getByText('acme-app')).toBeVisible();
    expect(d.getByText('source_linked')).toBeVisible();
    expect(d.getByText('/pricing/*')).toBeVisible();
  });

  it('shows a readout with the method, the interval, the windows and the status', async () => {
    const seen = record();
    await open(`/product/changes?annotation=${READOUT}`);
    const b = await block('Activation rate');
    expect(await b.findByText('+4.2 pp [+2.6 pp, +5.8 pp]')).toBeVisible();
    expect(b.getByText('pre/post (observational)')).toBeVisible();
    expect(b.getByText('Final')).toBeVisible();
    expect(b.getByText('4 pre / 3 post')).toBeVisible();
    expect(b.getByText('Aug 31 to Sep 28, 2026 · 26.2%')).toBeVisible();
    expect(b.getByText('Sep 28 to Oct 19, 2026 · 30.3%')).toBeVisible();
    await waitFor(() => {
      expect(impactCalls(seen)[0]?.body).toEqual({ annotation_id: READOUT });
    });
  });

  it('shows the trend, the flags, the A/B link and the confounders as chips', async () => {
    const readout = mockProduct.readouts.find((r) => r.annotation_id === READOUT);
    if (!readout) throw new Error('no readout');
    Object.assign(readout, {
      status: 'provisional',
      trend_estimate: -0.011,
      trend_disagrees: true,
      flags: ['confounded', 'traffic_mix_changed:country', 'trend_disagrees', 'worth_ab_test'],
      confounders: [
        {
          annotation_id: id(801),
          kind: 'data',
          label: 'Server-side CLI ingestion',
          ref: 'T-195',
          restricted: false,
        },
        {
          annotation_id: id(805),
          kind: 'flag',
          label: 'Restricted change',
          restricted: true,
        },
      ],
    });
    await open(`/product/changes?annotation=${READOUT}`);
    const b = await block('Activation rate');
    expect(await b.findByText('Provisional')).toBeVisible();
    expect(b.getByText('Trend-adjusted −1.1 pp')).toBeVisible();
    expect(b.getByText('trend disagrees')).toBeVisible();
    expect(b.getByText('confounded')).toBeVisible();
    expect(b.getByText('traffic mix changed: country')).toBeVisible();
    expect(b.getByRole('link', { name: 'Worth an A/B test' })).toBeVisible();
    const confounders = within(b.getByRole('list', { name: 'Overlapping changes' }));
    expect(confounders.getByText('Server-side CLI ingestion')).toBeVisible();
    expect(confounders.getByRole('link', { name: /T-195/ })).toBeVisible();
    expect(confounders.getByText('Restricted change')).toBeVisible();
    expect(confounders.getAllByRole('link')).toHaveLength(1);
  });

  it('says pending without numbers', async () => {
    const readout = mockProduct.readouts.find((r) => r.annotation_id === READOUT);
    if (!readout) throw new Error('no readout');
    Object.assign(readout, { status: 'pending', estimate: null, ci_low: null, ci_high: null });
    await open(`/product/changes?annotation=${READOUT}`);
    const b = await block('Activation rate');
    expect(await b.findByText('Pending')).toBeVisible();
    expect(b.queryByText(/pp/)).toBeNull();
  });

  it('says insufficient data without numbers', async () => {
    await open(`/product/changes?annotation=${id(801)}`);
    const b = await block('Activation rate');
    expect(await b.findByText('Insufficient data')).toBeVisible();
    expect(b.queryByText(/pp/)).toBeNull();
  });

  it('says "no clear change" when the interval includes zero', async () => {
    const readout = mockProduct.readouts.find((r) => r.annotation_id === READOUT);
    if (!readout) throw new Error('no readout');
    Object.assign(readout, {
      ci_low: -0.01,
      ci_high: 0.02,
      estimate: 0.005,
      no_clear_change: true,
    });
    await open(`/product/changes?annotation=${READOUT}`);
    const b = await block('Activation rate');
    expect(await b.findByText('+0.5 pp [−1.0 pp, +2.0 pp]')).toBeVisible();
    expect(b.getByText('no clear change')).toBeVisible();
  });

  it('adds a certified metric: impact:query with metric_keys, and a new block', async () => {
    const user = userEvent.setup();
    const seen = record();
    await open(`/product/changes?annotation=${READOUT}`);
    await block('Activation rate');
    await user.click(await screen.findByRole('button', { name: 'Add metric' }));
    // The metric on screen is not offered again.
    expect(screen.queryByRole('menuitem', { name: 'Activation rate' })).toBeNull();
    await user.click(await screen.findByRole('menuitem', { name: 'Weekly active workspaces' }));
    const b = await block('Weekly active workspaces');
    await b.findByText('pre/post (observational)');
    await waitFor(() => {
      expect(impactCalls(seen).map((c) => c.body)).toContainEqual({
        annotation_id: READOUT,
        metric_keys: ['MET-1'],
      });
    });
    await block('Activation rate');
  });

  it('offers certified metrics only', async () => {
    const user = userEvent.setup();
    const draft = mockProduct.metrics[3];
    if (!draft) throw new Error('no metric');
    draft.status = 'draft';
    await open(`/product/changes?annotation=${READOUT}`);
    await block('Activation rate');
    await user.click(await screen.findByRole('button', { name: 'Add metric' }));
    await screen.findByRole('menuitem', { name: 'Weekly active workspaces' });
    expect(screen.queryByRole('menuitem', { name: draft.name })).toBeNull();
  });

  it('shows a metric_not_certified answer inline', async () => {
    const user = userEvent.setup();
    await open(`/product/changes?annotation=${READOUT}`);
    await block('Activation rate');
    server.use(
      http.post('/api/v1/analytics/impact\\:query', async ({ request }) => {
        const body = (await request.json()) as { metric_keys?: string[] };
        return body.metric_keys
          ? problem(409, 'conflict', 'Only certified metrics get readouts', {
              reason: 'metric_not_certified',
            })
          : HttpResponse.json({ items: [] });
      }),
    );
    await user.click(await screen.findByRole('button', { name: 'Add metric' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Weekly active workspaces' }));
    expect(
      await screen.findByText('This metric is not certified, so it has no readouts.'),
    ).toBeVisible();
    expect(screen.queryByRole('group', { name: 'Weekly active workspaces' })).toBeNull();
  });

  it('hides the readouts when they are off (409 readouts_disabled)', async () => {
    server.use(
      http.post('/api/v1/analytics/impact\\:query', () =>
        problem(409, 'conflict', 'Readouts are off', { reason: 'readouts_disabled' }),
      ),
    );
    const seen = record();
    await open(`/product/changes?annotation=${READOUT}`);
    const d = within(await drawer());
    expect(
      await d.findByRole('heading', { name: 'Faster report generation shipped' }),
    ).toBeVisible();
    await waitFor(() => {
      expect(impactCalls(seen).length).toBeGreaterThan(0);
    });
    await waitFor(() => {
      expect(d.queryByRole('region', { name: 'Readouts' })).toBeNull();
    });
    expect(d.queryByRole('button', { name: 'Add metric' })).toBeNull();
    expect(d.queryByText(/pre\/post/)).toBeNull();
  });

  it('shows only "Restricted change" for a restricted change and asks for no readouts', async () => {
    const item = mockProduct.annotations[2];
    if (!item) throw new Error('no annotation');
    mockProduct.annotations[2] = {
      ...item,
      label: 'Restricted change',
      restricted: true,
      ref: null,
    };
    const seen = record();
    await open(`/product/changes?annotation=${item.id}`);
    const d = within(await drawer());
    expect(await d.findByRole('heading', { name: 'Restricted change' })).toBeVisible();
    expect(d.queryByRole('region', { name: 'Readouts' })).toBeNull();
    expect(d.queryByRole('button', { name: 'Add metric' })).toBeNull();
    expect(d.queryByRole('button', { name: 'Archive' })).toBeNull();
    expect(d.queryByRole('link')).toBeNull();
    expect(impactCalls(seen)).toHaveLength(0);
  });

  it('has no axe violations in the drawer', async () => {
    await open(`/product/changes?annotation=${READOUT}`);
    await block('Activation rate');
    expect(await runAxe(document.body)).toEqual([]);
  });
});

describe('Product analytics Changes: Archive (DT6a H1)', () => {
  it('is for the creator or an admin of a manual change, and for no automatic one', async () => {
    // Maya (admin) made AB-13 started (manual) and sees T-197 (automatic).
    await open(`/product/changes?annotation=${id(804)}`);
    expect(await within(await drawer()).findByRole('button', { name: 'Archive' })).toBeVisible();
  });

  it('is not offered on an automatic change', async () => {
    await open(`/product/changes?annotation=${READOUT}`);
    const d = within(await drawer());
    await d.findByRole('heading', { name: 'Faster report generation shipped' });
    expect(d.queryByRole('button', { name: 'Archive' })).toBeNull();
  });

  it("is not offered to a member on someone else's change", async () => {
    await open(`/product/changes?annotation=${id(804)}`, { user: TOM });
    const d = within(await drawer());
    await d.findByRole('heading', { name: 'AB-13 started' });
    expect(d.queryByRole('button', { name: 'Archive' })).toBeNull();
  });

  it('is offered to a member on their own change', async () => {
    const own = mockProduct.annotations[3];
    if (!own) throw new Error('no annotation');
    own.created_by = '0192f3a0-0000-7000-8000-000000000002';
    await open(`/product/changes?annotation=${own.id}`, { user: TOM });
    expect(await within(await drawer()).findByRole('button', { name: 'Archive' })).toBeVisible();
  });

  it('archives: the POST, the row gone, the drawer closed', async () => {
    const user = userEvent.setup();
    const { router } = await open('/product/changes');
    await user.click(await screen.findByText('AB-13 started'));
    await user.click(await within(await drawer()).findByRole('button', { name: 'Archive' }));
    await waitFor(() => {
      expect(writesTo(`${id(804)}:archive`)).toHaveLength(1);
    });
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(router.state.location.search).toEqual({});
    await waitFor(() => {
      expect(screen.queryByText('AB-13 started')).toBeNull();
    });
    expect(screen.getByText('Faster report generation shipped')).toBeVisible();
  });
});
