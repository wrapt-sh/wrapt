import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http } from 'msw';
import { afterEach, describe, expect, it } from 'vitest';
import { problem } from '@/mocks/http';
import { runAxe } from '../axe';
import { open, server, setupProductWorld } from './harness';

setupProductWorld();

afterEach(() => {
  server.events.removeAllListeners();
});

const LIST = '/api/v1/analytics/catalog/metrics';

/** The catalog list requests the screen makes from now on. */
function lists(): URLSearchParams[] {
  const seen: URLSearchParams[] = [];
  server.events.on('request:start', ({ request }) => {
    const url = new URL(request.url);
    if (url.pathname === LIST && request.method === 'GET') seen.push(url.searchParams);
  });
  return seen;
}

const table = async () => within(await screen.findByRole('region', { name: 'Catalog' }));
const rows = async () => (await table()).getAllByRole('row').slice(1);
const cells = (row: HTMLElement) =>
  within(row)
    .getAllByRole('cell')
    .map((c) => c.textContent);
const rowOf = async (name: string): Promise<HTMLElement> => {
  const link = await (await table()).findByRole('link', { name });
  const row = link.closest('tr');
  if (!row) throw new Error(`no row for ${name}`);
  return row;
};

async function view(url = '/product/catalog', session?: { user: number }) {
  const opened = await open(url, session);
  await rowOf('Activation rate');
  return opened;
}

describe('Product analytics Catalog tab (DT6b I5a, PA-FR-24)', () => {
  it('lists every metric with its key, owner, version, status and usage count', async () => {
    await view();
    const found = await rows();
    expect(found).toHaveLength(7);
    await waitFor(async () => {
      expect(cells(await rowOf('Activation rate'))).toEqual([
        'Activation rate',
        'MET-2',
        'Maya Lind',
        'v1',
        'Certified',
        '2',
      ]);
    });
    expect(cells(await rowOf('Invites per workspace'))).toEqual([
      'Invites per workspace',
      'MET-5',
      expect.stringContaining('Tom'),
      'v1',
      'Draft',
      expect.any(String),
    ]);
    expect(cells(await rowOf('Legacy signups'))[4]).toBe('Deprecated');
  });

  it('marks the certified metrics with a badge and no other', async () => {
    await view();
    expect(
      within(await rowOf('Activation rate')).getByRole('img', { name: 'Certified' }),
    ).toBeVisible();
    expect(
      within(await rowOf('Invites per workspace')).queryByRole('img', { name: 'Certified' }),
    ).toBeNull();
  });

  it('shows the pending version next to the certified one', async () => {
    const { mockProduct } = await import('@/mocks/product-analytics');
    const found = mockProduct.metrics.find((m) => m.key === 'MET-1');
    if (!found) throw new Error('no MET-1');
    found.current_version = 2;
    found.pending_version = true;
    await view();
    const row = await rowOf('Weekly active workspaces');
    expect(cells(row)[3]).toBe('v2 · certified v1');
  });

  it('filters by status, source and tag through the list endpoint and the URL', async () => {
    const user = userEvent.setup();
    const seen = lists();
    const { router } = await view();
    await user.click(screen.getByRole('combobox', { name: 'Status' }));
    await user.click(await screen.findByRole('option', { name: 'Draft' }));
    await waitFor(async () => {
      expect(await rows()).toHaveLength(1);
    });
    expect(seen.some((s) => s.get('status') === 'draft')).toBe(true);
    expect(router.state.location.search).toMatchObject({ status: 'draft' });
    expect(cells((await rows())[0] as HTMLElement)[0]).toBe('Invites per workspace');

    await user.click(screen.getByRole('combobox', { name: 'Status' }));
    await user.click(await screen.findByRole('option', { name: 'All statuses' }));
    await user.click(screen.getByRole('combobox', { name: 'Source' }));
    await user.click(await screen.findByRole('option', { name: 'Web' }));
    await waitFor(async () => {
      expect(await rows()).toHaveLength(1);
    });
    expect(cells((await rows())[0] as HTMLElement)[0]).toBe('Docs visitors');
    expect(seen.some((s) => s.get('source') === 'web')).toBe(true);
    expect(router.state.location.search).not.toHaveProperty('status');

    await user.click(screen.getByRole('combobox', { name: 'Source' }));
    await user.click(await screen.findByRole('option', { name: 'All sources' }));
    await user.click(screen.getByRole('combobox', { name: 'Tag' }));
    await user.click(await screen.findByRole('option', { name: 'growth' }));
    await waitFor(async () => {
      expect(await rows()).toHaveLength(1);
    });
    expect(seen.some((s) => s.get('tag') === 'growth')).toBe(true);
  });

  it('searches by text and keeps the text in the URL', async () => {
    const user = userEvent.setup();
    const seen = lists();
    const { router } = await view();
    await user.type(screen.getByRole('searchbox', { name: 'Search metrics' }), 'pass rate');
    await waitFor(async () => {
      expect(await rows()).toHaveLength(1);
    });
    expect(cells((await rows())[0] as HTMLElement)[0]).toBe('Quality Check pass rate');
    expect(seen.some((s) => s.get('q') === 'pass rate')).toBe(true);
    expect(router.state.location.search).toMatchObject({ q: 'pass rate' });
  });

  it('opens from the URL with its filters applied', async () => {
    await open('/product/catalog?status=deprecated');
    await rowOf('Legacy signups');
    expect(await rows()).toHaveLength(1);
    expect(screen.getByRole('combobox', { name: 'Status' })).toHaveTextContent('Deprecated');
  });

  it('says so when no metric matches', async () => {
    const user = userEvent.setup();
    await view();
    await user.type(screen.getByRole('searchbox', { name: 'Search metrics' }), 'zzz');
    expect(await screen.findByText('No metrics match.')).toBeVisible();
  });

  it('opens the metric page from the name link and from the row', async () => {
    const user = userEvent.setup();
    const { router } = await view();
    const link = within(await rowOf('Activation rate')).getByRole('link', {
      name: 'Activation rate',
    });
    expect(link).toHaveAttribute('href', '/product/metrics/MET-2');
    await user.click(within(await rowOf('Quality Check pass rate')).getByText('v1'));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/product/metrics/MET-4');
    });
  });

  it('shows an alert when the list cannot be read', async () => {
    server.use(http.get(LIST, () => problem(500, 'internal', 'Boom')));
    await open('/product/catalog');
    expect(await screen.findByRole('alert')).toHaveTextContent('The catalog could not be loaded.');
  });

  it('reads the usage count from the list and makes no usages request per row (DT6b I5)', async () => {
    const usageReads: string[] = [];
    server.events.on('request:start', ({ request }) => {
      const url = new URL(request.url);
      if (/\/metrics\/[^/]+\/usages$/.test(url.pathname)) usageReads.push(url.pathname);
    });
    await view();
    expect(cells(await rowOf('Activation rate'))[5]).toBe('2');
    expect(usageReads).toEqual([]);
  });

  it('has no serious accessibility violations', async () => {
    const { container } = await view();
    await waitFor(async () => {
      expect(cells(await rowOf('Activation rate'))[5]).toBe('2');
    });
    expect(await runAxe(container)).toEqual([]);
  });
});
