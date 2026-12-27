import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { mockProduct } from '@/mocks/product-analytics';
import { runAxe } from '../axe';
import { open, server, setupProductWorld, writesTo } from './harness';

const downloads = vi.hoisted(() => ({ files: [] as { blob: Blob; name: string }[] }));
vi.mock('@/shell/download', () => ({
  downloadBlob: (blob: Blob, name: string) => {
    downloads.files.push({ blob, name });
  },
}));

setupProductWorld();

afterEach(() => {
  server.events.removeAllListeners();
  downloads.files.length = 0;
});

interface Seen {
  path: string;
  body: Record<string, unknown> | undefined;
}

/** Every `POST /analytics:query` the screen makes from now on, with its JSON body. */
function queries(): Seen[] {
  const seen: Seen[] = [];
  server.events.on('request:start', ({ request }) => {
    const url = new URL(request.url);
    if (request.method !== 'POST' || url.pathname !== '/api/v1/analytics:query') return;
    const entry: Seen = { path: url.pathname, body: undefined };
    seen.push(entry);
    void request
      .clone()
      .json()
      .then((b: Record<string, unknown>) => {
        entry.body = b;
      });
  });
  return seen;
}
const last = async (seen: Seen[]) => {
  await waitFor(() => {
    expect(seen.at(-1)?.body).toBeDefined();
  });
  return seen.at(-1)?.body as Record<string, unknown>;
};

const panel = async (name: string) => within(await screen.findByRole('region', { name }));

async function pick(user: ReturnType<typeof userEvent.setup>, name: string, option: string) {
  await user.click(screen.getByRole('combobox', { name }));
  await user.click(await screen.findByRole('option', { name: option }));
}

/** The result table is there: the save and export buttons wait for it. */
const results = async () => (await (await panel('Results')).findAllByRole('row')).length;

async function view(url = '/product/explore') {
  const opened = await open(url);
  await screen.findByRole('combobox', { name: 'Event A' });
  return opened;
}

describe('Product analytics Explore tab (DT6b I5a, PA-FR-29)', () => {
  it('starts with one trend series over the most seen event and draws it', async () => {
    const seen = queries();
    await view();
    const body = await last(seen);
    expect(body).toMatchObject({
      kind: 'trend',
      namespace: 'acme',
      grain: 'week',
      range: { last: '12w' },
      series: [{ id: 'A', event: 'import_started', measure: { type: 'count' } }],
    });
    expect(await screen.findByRole('figure', { name: 'Trend' })).toBeVisible();
    expect(screen.getByRole('combobox', { name: 'Event A' })).toHaveTextContent('Import started');
  });

  it('changes the series and sends the new query', async () => {
    const user = userEvent.setup();
    const seen = queries();
    await view();
    await pick(user, 'Event A', 'Repo connected');
    await pick(user, 'Measure A', 'Unique workspaces');
    await waitFor(async () => {
      expect(await last(seen)).toMatchObject({
        series: [
          { id: 'A', event: 'repo_connected', measure: { type: 'unique', unit: 'account' } },
        ],
      });
    });
  });

  it('asks a sum for its property before it queries', async () => {
    const user = userEvent.setup();
    const seen = queries();
    await view();
    await last(seen);
    await pick(user, 'Measure A', 'Sum of a property');
    const before = seen.length;
    await user.type(screen.getByRole('textbox', { name: 'Property A' }), 'amount');
    await waitFor(async () => {
      expect(await last(seen)).toMatchObject({
        series: [{ id: 'A', measure: { type: 'sum', property: 'amount' } }],
      });
    });
    expect(seen.length).toBeGreaterThan(before - 1);
  });

  it('adds up to six series and removes one', async () => {
    const user = userEvent.setup();
    await view();
    for (let i = 0; i < 5; i++)
      await user.click(screen.getByRole('button', { name: 'Add series' }));
    expect(screen.getByRole('combobox', { name: 'Event F' })).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Add series' })).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Remove series C' }));
    expect(screen.queryByRole('combobox', { name: 'Event C' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Add series' })).toBeVisible();
  });

  it('sends a formula over the series and shows its series in the table', async () => {
    const user = userEvent.setup();
    const seen = queries();
    await view();
    await user.click(screen.getByRole('button', { name: 'Add series' }));
    await user.type(screen.getByRole('textbox', { name: 'Formula' }), 'A / B');
    await waitFor(async () => {
      expect(await last(seen)).toMatchObject({ formula: 'A / B' });
    });
    const results = await panel('Results');
    await waitFor(() => {
      const heads = results.getAllByRole('columnheader').map((h) => h.textContent);
      expect(heads).toEqual(['Date', 'A', 'B', 'Formula']);
    });
  });

  it('names a wrong formula and does not send it', async () => {
    const user = userEvent.setup();
    const seen = queries();
    await view();
    await last(seen);
    const before = seen.length;
    await user.type(screen.getByRole('textbox', { name: 'Formula' }), 'A / C');
    expect(await screen.findByText('There is no series C.')).toBeVisible();
    expect(screen.getByRole('textbox', { name: 'Formula' })).toBeInvalid();
    expect(seen.slice(before).some((s) => s.body && 'formula' in s.body)).toBe(false);
  });

  it('keeps the range, granularity and comparison in the URL and the query', async () => {
    const user = userEvent.setup();
    const seen = queries();
    const { router } = await view();
    await user.click(screen.getByRole('button', { name: '26w' }));
    await user.click(screen.getByRole('button', { name: 'Month' }));
    await user.click(screen.getByRole('button', { name: 'Compare' }));
    await waitFor(async () => {
      expect(await last(seen)).toMatchObject({
        range: { last: '26w' },
        grain: 'month',
        compare: 'previous_period',
      });
    });
    expect(router.state.location.search).toMatchObject({
      range: 26,
      grain: 'month',
      compare: 'previous_period',
    });
  });

  it('switches to a breakdown by a property and tabulates the rows', async () => {
    const user = userEvent.setup();
    const seen = queries();
    const { router } = await view();
    await user.click(screen.getByRole('button', { name: 'Breakdown' }));
    await waitFor(async () => {
      expect(await last(seen)).toMatchObject({
        kind: 'breakdown',
        fields: ['event'],
        measure: { id: 'A', event: 'import_started' },
      });
    });
    await user.click(screen.getByRole('button', { name: /^Segment:/ }));
    await user.click(await screen.findByRole('menuitemradio', { name: 'country' }));
    await waitFor(async () => {
      expect(await last(seen)).toMatchObject({ kind: 'breakdown', fields: ['country'] });
    });
    expect(router.state.location.search).toMatchObject({ mode: 'breakdown', split: 'country' });
    const results = await panel('Results');
    await waitFor(() => {
      expect(results.getAllByRole('columnheader').map((h) => h.textContent)).toEqual([
        'country',
        'A',
        'Units',
      ]);
    });
    const rows = results.getAllByRole('row').slice(1);
    expect(within(rows[0] as HTMLElement).getAllByRole('cell')[0]).toHaveTextContent('DE');
  });

  it('opens in breakdown mode from the URL', async () => {
    const seen = queries();
    await open('/product/explore?mode=breakdown&split=country');
    expect(await last(seen)).toMatchObject({ kind: 'breakdown', fields: ['country'] });
  });

  it('saves the trend as an insight with its query', async () => {
    const user = userEvent.setup();
    await view();
    await screen.findByRole('figure', { name: 'Trend' });
    await results();
    await user.click(screen.getByRole('button', { name: 'Save as insight' }));
    const dialog = await screen.findByRole('dialog');
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'Sessions per week');
    await user.click(within(dialog).getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(writesTo('/api/v1/product/insights')).toHaveLength(1);
    });
    expect(writesTo('/api/v1/product/insights')[0]?.body).toMatchObject({
      kind: 'trend',
      name: 'Sessions per week',
      namespace: 'acme',
      query: { kind: 'trend', series: [{ id: 'A', event: 'import_started' }] },
    });
    expect(await screen.findByText('Saved Sessions per week')).toBeVisible();
    expect(mockProduct.insights.some((i) => i.name === 'Sessions per week')).toBe(true);
  });

  it('saves a breakdown as a breakdown insight', async () => {
    const user = userEvent.setup();
    await view('/product/explore?mode=breakdown&split=country');
    await results();
    await user.click(screen.getByRole('button', { name: 'Save as insight' }));
    const dialog = await screen.findByRole('dialog');
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'By country');
    await user.click(within(dialog).getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(writesTo('/api/v1/product/insights')[0]?.body).toMatchObject({
        kind: 'breakdown',
        query: { kind: 'breakdown', fields: ['country'] },
      });
    });
  });

  it('shows the server problem of a name that does not fit', async () => {
    const user = userEvent.setup();
    await view();
    await results();
    await user.click(screen.getByRole('button', { name: 'Save as insight' }));
    const dialog = await screen.findByRole('dialog');
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), ' ');
    await user.click(within(dialog).getByRole('button', { name: 'Save' }));
    expect(await within(dialog).findByText('Give the insight a name.')).toBeVisible();
    expect(writesTo('/api/v1/product/insights')).toHaveLength(0);
  });

  it('saves the series as a metric draft and opens its page', async () => {
    const user = userEvent.setup();
    const { router } = await view();
    await screen.findByRole('figure', { name: 'Trend' });
    await user.click(screen.getByRole('button', { name: 'Save as metric draft' }));
    const dialog = await screen.findByRole('dialog');
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'Session starts');
    await user.click(within(dialog).getByRole('button', { name: 'Create draft' }));
    await waitFor(() => {
      expect(writesTo('/api/v1/analytics/catalog/metrics')).toHaveLength(1);
    });
    expect(writesTo('/api/v1/analytics/catalog/metrics')[0]?.body).toMatchObject({
      spec: {
        name: 'Session starts',
        slug: 'session_starts',
        namespace: 'acme',
        source: 'product',
        type: 'count',
        event: 'import_started',
      },
    });
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/product\/metrics\/MET-\d+$/);
    });
  });

  it('explains why two unrelated series cannot be a metric draft', async () => {
    const user = userEvent.setup();
    await view();
    await user.click(screen.getByRole('button', { name: 'Add series' }));
    await user.type(screen.getByRole('textbox', { name: 'Formula' }), 'A + B');
    const button = screen.getByRole('button', { name: 'Save as metric draft' });
    await waitFor(() => {
      expect(button).toBeDisabled();
    });
    expect(button).toHaveAccessibleDescription(
      'A metric draft is one series, or the formula A / B.',
    );
  });

  it('exports the result table as CSV', async () => {
    const user = userEvent.setup();
    await view();
    await screen.findByRole('figure', { name: 'Trend' });
    await results();
    await user.click(screen.getByRole('button', { name: 'Export CSV' }));
    const file = downloads.files[0];
    expect(file?.name).toBe('explore-trend-acme.csv');
    const text = (await file?.blob.text()) ?? '';
    const lines = text.trim().split('\r\n');
    expect(lines[0]).toBe('Date,A');
    expect(lines).toHaveLength(13);
    expect(lines[1]).toMatch(/^2026-07-27,\d+$/);
  });

  it('exports a breakdown with its field as the first column', async () => {
    const user = userEvent.setup();
    await view('/product/explore?mode=breakdown&split=country');
    await screen.findByText('DE');
    await user.click(screen.getByRole('button', { name: 'Export CSV' }));
    const text = (await downloads.files[0]?.blob.text()) ?? '';
    expect(text.split('\r\n')[0]).toBe('country,A,Units');
    expect(downloads.files[0]?.name).toBe('explore-breakdown-acme.csv');
  });

  it('says the query failed and offers a retry', async () => {
    const { http } = await import('msw');
    const { problem } = await import('@/mocks/http');
    server.use(http.post('/api/v1/analytics\\:query', () => problem(500, 'internal', 'Boom')));
    await view();
    expect(await screen.findByRole('alert')).toHaveTextContent('This query could not be run.');
    expect(screen.getByRole('button', { name: 'Retry' })).toBeVisible();
  });

  it('has no serious accessibility violations', async () => {
    const { container } = await view();
    await screen.findByRole('figure', { name: 'Trend' });
    await (await panel('Results')).findAllByRole('row');
    expect(await runAxe(container)).toEqual([]);
  });
});
