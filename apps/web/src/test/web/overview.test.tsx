/**
 * The Web Overview with data (DT5b B2, B5, B6): tiles and deltas, the chart and the three panels,
 * the range and the filters going into the request, On the site now polling, saved views and CSV.
 * Fictional data only.
 */
import type { Overview } from '@wrapt/api-client/platform';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockViews, type MockView } from '@/mocks/views';
import { mockProduct } from '@/mocks/product-analytics';
import { mockWeb, overviewFor } from '@/mocks/web-analytics';
import { runAxe } from '../axe';
import { open, server, setupWebWorld } from './harness';

const downloads = vi.hoisted(() => ({ files: [] as { blob: Blob; name: string }[] }));
vi.mock('@/shell/download', () => ({
  downloadBlob: (blob: Blob, name: string) => {
    downloads.files.push({ blob, name });
  },
}));

setupWebWorld();

const OVERVIEW = '/api/v1/web/properties/:property/overview';

/** The mock's answer for `url`, edited by `edit`. */
function serve(edit: (o: Overview) => void = () => undefined) {
  const urls: URL[] = [];
  server.use(
    http.get(OVERVIEW, ({ request }) => {
      const url = new URL(request.url);
      urls.push(url);
      const body = overviewFor(url);
      edit(body);
      return HttpResponse.json(body);
    }),
  );
  return urls;
}

const tile = (name: string) => screen.findByRole('group', { name });
const tone = (el: HTMLElement) => el.querySelector('[data-tone]')?.getAttribute('data-tone');

beforeEach(() => {
  downloads.files.length = 0;
});

describe('Overview tiles (B5)', () => {
  it('shows the values and deltas as the mockup computes them', async () => {
    serve((o) => {
      o.tiles.visitors = { value: 1000, previous: 800 };
      o.tiles.sessions = { value: 1200, previous: 1500 };
      o.tiles.signups = { value: 40, previous: 0 };
      o.tiles.signup_rate = { value: 0.04, previous: 0.05 };
    });
    await open('/web');
    const visitors = within(await tile('Visitors'));
    expect(visitors.getByText('1,000')).toBeVisible();
    expect(visitors.getByText('+25.0% vs previous 30 days')).toBeVisible();
    expect(tone(await tile('Visitors'))).toBe('good');
    const sessions = within(await tile('Sessions'));
    expect(sessions.getByText('1,200')).toBeVisible();
    expect(sessions.getByText('−20.0% vs previous 30 days')).toBeVisible();
    expect(tone(await tile('Sessions'))).toBe('bad');
    const signups = within(await tile('Signups'));
    expect(signups.getByText('No earlier data in range')).toBeVisible();
    expect(tone(await tile('Signups'))).toBe('muted');
    const rate = within(await tile('Signup rate'));
    expect(rate.getByText('4.00%')).toBeVisible();
    expect(rate.getByText('-1.00 pp vs previous 30 days')).toBeVisible();
    expect(tone(await tile('Signup rate'))).toBe('bad');
  });

  it('shows a dash under the signup rate without a previous value, and "previous period" for a custom range', async () => {
    serve((o) => {
      o.tiles.signup_rate = { value: 0.02, previous: null };
    });
    await open('/web?range=custom&from=2026-10-01&to=2026-10-10');
    const rate = within(await tile('Signup rate'));
    expect(rate.getByText('2.00%')).toBeVisible();
    expect(rate.getByText('–')).toBeVisible();
    expect(within(await tile('Visitors')).getByText(/vs previous period$/)).toBeVisible();
  });

  it('labels an estimated visitor count and explains the cookieless share', async () => {
    serve((o) => {
      o.tiles.visitors_estimate = { estimate: true, cookieless_share: 0.18 };
    });
    await open('/web');
    const visitors = within(await tile('Visitors'));
    const label = visitors.getByText('includes estimate');
    expect(label).toBeVisible();
    expect(label.closest('[title]')?.getAttribute('title')).toMatch(/18% of visitors/);
  });

  it('shows no estimate label for an exact count', async () => {
    serve();
    await open('/web');
    await tile('Visitors');
    expect(screen.queryByText('includes estimate')).toBeNull();
  });

  it('shows the consent mix and the bot share under the tiles', async () => {
    serve((o) => {
      o.consent_mix = [
        { state: 'granted', sessions: 610, share: 0.61 },
        { state: 'exempt', sessions: 240, share: 0.24 },
        { state: 'unknown', sessions: 150, share: 0.15 },
      ];
      o.bot_share = 0.042;
    });
    await open('/web');
    const line = await screen.findByLabelText('Consent and bots');
    expect(line.textContent).toBe(
      'Consent: 61% granted · 24% exempt · 15% unknown · Bots excluded: 4.2%',
    );
  });

  it('keeps the empty state when the property has no data', async () => {
    serve((o) => {
      o.has_data = false;
    });
    await open('/web');
    expect(await screen.findByRole('region', { name: 'Tracker' })).toBeVisible();
    expect(screen.queryByRole('group', { name: 'Visitors' })).toBeNull();
    expect(screen.getByText('No visits recorded yet')).toBeVisible();
  });
});

describe('Overview panels (B5)', () => {
  it('draws the chart, Sources, Top pages and Countries from the response', async () => {
    serve();
    await open('/web');
    const figure = await screen.findByRole('figure');
    expect(figure.querySelector('path[data-series="visitors"]')).not.toBeNull();
    const sources = within(await screen.findByRole('region', { name: 'Sources' }));
    expect(sources.getByText('Google organic')).toBeVisible();
    expect(sources.getByText(/34%$/)).toBeVisible();
    const pages = within(await screen.findByRole('region', { name: 'Top pages' }));
    expect(pages.getAllByRole('columnheader').map((h) => h.textContent)).toEqual([
      'Page',
      'Views',
      'Bounce',
    ]);
    expect(pages.getByRole('cell', { name: '/pricing' })).toBeVisible();
    const countries = within(await screen.findByRole('region', { name: 'Countries' }));
    expect(countries.getByText('United States')).toBeVisible();
    expect(countries.getByText('Germany')).toBeVisible();
  });

  it('is a figure with the automatic summary, from the shared chart kit', async () => {
    serve((o) => {
      o.series = [
        { day: '2026-10-05', visitors: 100, signups: 2 },
        { day: '2026-10-06', visitors: 300, signups: 7 },
        { day: '2026-10-07', visitors: 200, signups: 4 },
      ];
    });
    await open('/web');
    const figure = await screen.findByRole('figure');
    const caption = figure.querySelector('figcaption');
    expect(caption).toHaveTextContent('Visitors per day');
    expect(caption).toHaveTextContent(
      'Visitors, Oct 5 – Oct 7, daily: min 100, max 300 (Oct 6), last 200.',
    );
  });

  it('shows the daily values in a table through the Chart / Table toggle', async () => {
    serve((o) => {
      o.series = [
        { day: '2026-10-05', visitors: 100, signups: 2 },
        { day: '2026-10-06', visitors: 3000, signups: 7 },
      ];
    });
    await open('/web');
    const panel = within(await screen.findByRole('region', { name: 'Visitors per day' }));
    await userEvent.click(await panel.findByRole('button', { name: 'Table' }));
    const table = within(panel.getByRole('table'));
    expect(table.getAllByRole('columnheader').map((h) => h.textContent)).toEqual([
      'Day',
      'Visitors',
      'Signups',
    ]);
    const rows = table.getAllByRole('row').slice(1);
    expect(
      rows.map((r) => Array.from(r.querySelectorAll('th,td')).map((c) => c.textContent)),
    ).toEqual([
      ['Mon, Oct 5', '100', '2'],
      ['Tue, Oct 6', '3,000', '7'],
    ]);
    await userEvent.click(panel.getByRole('button', { name: 'Chart' }));
    expect(panel.queryByRole('table')).toBeNull();
  });

  it('reads the day, the value and the signups with the keyboard', async () => {
    serve((o) => {
      o.series = [
        { day: '2026-10-05', visitors: 100, signups: 2 },
        { day: '2026-10-06', visitors: 300, signups: 7 },
      ];
    });
    await open('/web');
    const plot = await screen.findByRole('group', { name: /Visitors per day chart/ });
    act(() => {
      plot.focus();
    });
    await userEvent.keyboard('{Home}');
    const tip = await screen.findByRole('tooltip');
    expect(tip.textContent).toContain('Mon, Oct 5');
    expect(tip.textContent).toContain('Visitors: 100');
    expect(tip.textContent).toContain('Signups: 2');
    await userEvent.keyboard('{End}');
    expect((await screen.findByRole('tooltip')).textContent).toContain('Signups: 7');
  });
});

describe('Range, filters and compare (B5)', () => {
  it('sends a custom range and a filter, and every panel shows the filtered response', async () => {
    const urls = serve();
    await open(
      '/web?range=custom&from=2026-10-01&to=2026-10-10&filter=%5B%22country%3Aeq%3ADE%22%5D',
    );
    await screen.findByRole('group', { name: 'Visitors' });
    const last = () => urls[urls.length - 1] as URL;
    expect(last().searchParams.get('from')).toBe('2026-10-01');
    expect(last().searchParams.get('to')).toBe('2026-10-10');
    expect(last().searchParams.get('range')).toBeNull();
    expect(last().searchParams.getAll('filter')).toEqual(['country:eq:DE']);
    // The filtered mock answers with Germany only, fewer visitors, and a chip names the filter.
    const countries = within(screen.getByRole('region', { name: 'Countries' }));
    expect(countries.getByText('Germany')).toBeVisible();
    expect(countries.queryByText('United States')).toBeNull();
    expect(screen.getByRole('button', { name: 'Remove filter country is DE' })).toBeVisible();
    const unfiltered = overviewFor(new URL('http://x.example/o?from=2026-10-01&to=2026-10-10'));
    const filtered = overviewFor(last());
    expect(filtered.tiles.visitors.value).toBeLessThan(unfiltered.tiles.visitors.value);
    expect(
      within(await tile('Visitors')).getByText(
        filtered.tiles.visitors.value.toLocaleString('en-US'),
      ),
    ).toBeVisible();
    expect(filtered.pages.length).toBeGreaterThan(0);
    expect(filtered.series.length).toBe(10);
  });

  it('adds a filter from a Countries row and removes it with its chip', async () => {
    const user = userEvent.setup();
    const urls = serve();
    const { router } = await open('/web');
    const countries = within(await screen.findByRole('region', { name: 'Countries' }));
    await user.click(countries.getByRole('button', { name: 'Filter by Germany' }));
    await waitFor(() => {
      expect(urls[urls.length - 1]?.searchParams.getAll('filter')).toEqual(['country:eq:DE']);
    });
    expect(router.state.location.search).toMatchObject({ filter: ['country:eq:DE'] });
    await user.click(await screen.findByRole('button', { name: 'Remove filter country is DE' }));
    await waitFor(() => {
      expect(router.state.location.search).not.toHaveProperty('filter');
    });
    // The unfiltered answer is back (from the cache or a new request).
    expect(await screen.findByText('United States')).toBeVisible();
    expect(screen.queryByRole('button', { name: /^Remove filter/ })).toBeNull();
  });

  it('gives Sources and Top pages rows no filter action (C3 cannot filter by channel or path)', async () => {
    serve();
    await open('/web');
    const sources = within(await screen.findByRole('region', { name: 'Sources' }));
    expect(sources.queryByRole('button', { name: /^Filter by/ })).toBeNull();
    const pages = within(screen.getByRole('region', { name: 'Top pages' }));
    expect(pages.queryByRole('button', { name: /^Filter by/ })).toBeNull();
  });

  it('opens the filter picker with / and adds a filter from it', async () => {
    const user = userEvent.setup();
    const urls = serve();
    await open('/web');
    await screen.findByRole('group', { name: 'Visitors' });
    await user.keyboard('/');
    const dialog = within(await screen.findByRole('dialog', { name: 'Add filter' }));
    await user.click(dialog.getByRole('combobox', { name: 'Field' }));
    await user.click(await screen.findByRole('option', { name: 'Browser' }));
    await user.type(dialog.getByRole('textbox', { name: 'Value' }), 'Firefox');
    await user.click(dialog.getByRole('button', { name: 'Add filter' }));
    await waitFor(() => {
      expect(urls[urls.length - 1]?.searchParams.getAll('filter')).toEqual(['browser:eq:Firefox']);
    });
  });

  it('turns the previous-period comparison off', async () => {
    const user = userEvent.setup();
    const urls = serve();
    await open('/web');
    await user.click(await screen.findByRole('button', { name: 'Compare: previous period' }));
    await waitFor(() => {
      expect(urls[urls.length - 1]?.searchParams.get('compare')).toBe('none');
    });
    expect(await screen.findByRole('button', { name: 'Compare: off' })).toBeVisible();
  });

  it('sets a custom range from the popover and refuses from after to', async () => {
    const user = userEvent.setup();
    const urls = serve();
    const { router } = await open('/web');
    const group = await screen.findByRole('group', { name: 'Date range' });
    await user.click(within(group).getByRole('button', { name: 'Custom' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Custom range' }));
    fireEvent.change(dialog.getByLabelText('From'), { target: { value: '2026-10-09' } });
    fireEvent.change(dialog.getByLabelText('To'), { target: { value: '2026-10-02' } });
    await user.click(dialog.getByRole('button', { name: 'Apply' }));
    expect(await dialog.findByText('From must be on or before To.')).toBeVisible();
    fireEvent.change(dialog.getByLabelText('To'), { target: { value: '2026-10-12' } });
    await user.click(dialog.getByRole('button', { name: 'Apply' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({
        range: 'custom',
        from: '2026-10-09',
        to: '2026-10-12',
      });
    });
    await waitFor(() => {
      expect(urls[urls.length - 1]?.searchParams.get('from')).toBe('2026-10-09');
    });
  });

  it('shows the problem of an unsupported filter inline and keeps the chip removable', async () => {
    const user = userEvent.setup();
    await open('/web?filter=%5B%22channel%3Aeq%3ADirect%22%5D');
    const alert = await screen.findByRole('alert');
    expect(alert.textContent).toMatch(/does not filter web reports by `channel`/);
    await user.click(screen.getByRole('button', { name: 'Remove filter channel is Direct' }));
    expect(await screen.findByRole('group', { name: 'Visitors' })).toBeVisible();
    expect(screen.queryByRole('alert')).toBeNull();
  });
});

describe('On the site now (B2)', () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it('shows the count and the top page, and updates on the next 10 s refetch', async () => {
    serve();
    vi.useFakeTimers({ shouldAdvanceTime: true });
    await open('/web');
    const now = within(await tile('On the site now'));
    expect(await now.findByText('23')).toBeVisible();
    expect(now.getByText('4 on /pricing')).toBeVisible();
    mockWeb.live = { now: 31, top: { path: '/docs/quickstart', visitors: 9 } };
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10_500);
    });
    const again = within(await tile('On the site now'));
    expect(await again.findByText('31')).toBeVisible();
    expect(again.getByText('9 on /docs/quickstart')).toBeVisible();
  });
});

describe('Saved views and CSV (B6)', () => {
  const view = (layout: Record<string, unknown>): MockView => ({
    id: '0192f3d0-0000-7000-8000-0000000000a1',
    collection: 'web_overview',
    name: 'Germany, last week',
    owner_id: MOCK_USERS[0]?.user.id ?? '',
    shared: false,
    rank: 0,
    version: 1,
    created_at: '2026-10-24T10:00:00Z',
    updated_at: '2026-10-24T10:00:00Z',
    query: {},
    layout,
  });

  it('restores the range and the filters of a saved view', async () => {
    const user = userEvent.setup();
    const saved = view({
      range: 'custom',
      from: '2026-10-01',
      to: '2026-10-07',
      filter: ['country:eq:DE'],
    });
    mockViews.items.set(saved.id, saved);
    const urls = serve();
    const { router } = await open('/web');
    await screen.findByRole('group', { name: 'Visitors' });
    await user.click(await screen.findByRole('button', { name: 'Saved views' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Germany, last week' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({
        range: 'custom',
        from: '2026-10-01',
        to: '2026-10-07',
        filter: ['country:eq:DE'],
      });
    });
    await waitFor(() => {
      const last = urls[urls.length - 1];
      expect(last?.searchParams.get('from')).toBe('2026-10-01');
      expect(last?.searchParams.getAll('filter')).toEqual(['country:eq:DE']);
    });
    const countries = within(screen.getByRole('region', { name: 'Countries' }));
    expect(await countries.findByText('Germany')).toBeVisible();
    expect(countries.queryByText('United States')).toBeNull();
  });

  it('saves the current range and filters into the web_overview collection', async () => {
    const user = userEvent.setup();
    serve();
    await open('/web?range=7&filter=%5B%22browser%3Aeq%3AFirefox%22%5D');
    await screen.findByRole('group', { name: 'Visitors' });
    await user.click(await screen.findByRole('button', { name: 'Saved views' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Save current view' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Save current view' }));
    await user.type(dialog.getByRole('textbox', { name: 'Name' }), 'Firefox week');
    await user.click(dialog.getByRole('button', { name: 'Save view' }));
    await waitFor(() => {
      expect([...mockViews.items.values()].some((v) => v.name === 'Firefox week')).toBe(true);
    });
    const saved = [...mockViews.items.values()].find((v) => v.name === 'Firefox week');
    expect(saved?.collection).toBe('web_overview');
    expect(saved?.layout).toMatchObject({ range: 7, filter: ['browser:eq:Firefox'] });
  });

  it('downloads Top pages as CSV equal to the filtered table rows', async () => {
    const user = userEvent.setup();
    serve();
    await open('/web?filter=%5B%22country%3Aeq%3ADE%22%5D');
    const pages = within(await screen.findByRole('region', { name: 'Top pages' }));
    await user.click(pages.getByRole('button', { name: 'Download Top pages as CSV' }));
    expect(downloads.files).toHaveLength(1);
    const file = downloads.files[0];
    expect(file?.name).toBe('top-pages-acme-site-country-eq-DE.csv');
    const text = (await file?.blob.text()) ?? '';
    const lines = text.trim().split('\r\n');
    expect(lines[0]).toBe('# Filters: country:eq:DE');
    expect(lines[1]).toBe('Page,Views %,Bounce %');
    const rows = pages
      .getAllByRole('row')
      .slice(1)
      .map((r) =>
        within(r)
          .getAllByRole('cell')
          .map((c) => c.textContent),
      );
    expect(lines.slice(2).map((l) => l.split(','))).toEqual(
      rows.map(([p, v, b]) => [p, (v ?? '').replace('%', ''), (b ?? '').replace('%', '')]),
    );
  });

  it('downloads Sources and Countries as CSV too', async () => {
    const user = userEvent.setup();
    serve();
    await open('/web');
    const sources = within(await screen.findByRole('region', { name: 'Sources' }));
    await user.click(sources.getByRole('button', { name: 'Download Sources as CSV' }));
    const countries = within(screen.getByRole('region', { name: 'Countries' }));
    await user.click(countries.getByRole('button', { name: 'Download Countries as CSV' }));
    expect(downloads.files.map((f) => f.name)).toEqual([
      'sources-acme-site.csv',
      'countries-acme-site.csv',
    ]);
    expect(((await downloads.files[1]?.blob.text()) ?? '').split('\r\n')[0]).toBe(
      'Country,Visitors,Share',
    );
  });
});

describe('accessibility', () => {
  it.each(['light', 'dark'])('has no axe violations on the Overview in %s', async (theme) => {
    document.documentElement.dataset['theme'] = theme;
    serve();
    const { container } = await open('/web');
    await screen.findByRole('group', { name: 'Visitors' });
    await screen.findByRole('region', { name: 'Countries' });
    expect(await runAxe(container)).toEqual([]);
    delete document.documentElement.dataset['theme'];
  });
});

describe('Overview annotation markers (DT6b W)', () => {
  const days = [
    { day: '2026-10-05', visitors: 100, signups: 2 },
    { day: '2026-10-06', visitors: 300, signups: 7 },
    { day: '2026-10-07', visitors: 200, signups: 4 },
  ];
  const note = (id: string, at: string, label: string, ref: string | null) =>
    ({
      id,
      kind: 'experiment',
      label,
      at,
      ref,
      restricted: false,
      namespace: null,
      archived_at: null,
    }) as unknown as (typeof mockProduct.annotations)[number];

  it('draws the namespace annotations of the report days, numbered, with a legend', async () => {
    serve((o) => {
      o.series = days;
      o.range = { from: '2026-10-05', to: '2026-10-07', days: 3 };
    });
    mockProduct.annotations.splice(
      0,
      mockProduct.annotations.length,
      note('b', '2026-10-07T09:00:00Z', 'Blog post reached Hacker News', null),
      note('a', '2026-10-06T09:00:00Z', 'AB-14 started on /pricing', 'AB-14'),
      note('old', '2026-09-01T09:00:00Z', 'Outside the range', null),
    );
    await open('/web');
    const panel = within(await screen.findByRole('region', { name: 'Visitors per day' }));
    const legend = within(await panel.findByRole('list', { name: 'Annotations' }));
    expect(legend.getAllByRole('listitem').map((li) => li.textContent)).toEqual([
      expect.stringMatching(/^1Oct 6: AB-14 started on \/pricing/),
      expect.stringMatching(/^2Oct 7: Blog post reached Hacker News$/),
    ]);
    expect(panel.getByText(/Numbered markers are launches and experiments/)).toBeVisible();
    const figure = await screen.findByRole('figure');
    expect(figure.querySelectorAll('[data-annotation]')).toHaveLength(2);
  });

  it('asks for the property namespace and the report days only', async () => {
    const seen: URL[] = [];
    server.use(
      http.get('/api/v1/analytics/annotations', ({ request }) => {
        seen.push(new URL(request.url));
        return HttpResponse.json({ items: [], next_cursor: null });
      }),
    );
    serve((o) => {
      o.range = { from: '2026-10-05', to: '2026-10-07', days: 3 };
    });
    await open('/web');
    await screen.findByRole('figure');
    await waitFor(() => {
      expect(seen.length).toBeGreaterThan(0);
    });
    const q = seen[0]?.searchParams;
    expect(q?.get('namespace')).toBeTruthy();
    expect(q?.get('from')).toBe('2026-10-05T00:00:00.000Z');
    expect(q?.get('to')).toBe('2026-10-08T00:00:00.000Z');
  });

  it('shows no note, legend or marker without annotations', async () => {
    serve();
    mockProduct.annotations.splice(0, mockProduct.annotations.length);
    await open('/web');
    const panel = within(await screen.findByRole('region', { name: 'Visitors per day' }));
    await screen.findByRole('figure');
    expect(panel.queryByRole('list', { name: 'Annotations' })).toBeNull();
    expect(panel.queryByText(/Numbered markers/)).toBeNull();
  });
});
