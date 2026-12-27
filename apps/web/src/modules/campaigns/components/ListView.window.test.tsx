import { cleanup, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { CampaignsSearch } from '../search-params';
import type { Campaign } from '../types';
import {
  installServer,
  makeCampaign,
  navigate,
  page,
  renderWithQuery,
  respondWith,
} from './test-kit';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.sdkMock(await importOriginal<Record<string, unknown>>());
});
vi.mock('@tanstack/react-router', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.routerMock(await importOriginal<Record<string, unknown>>());
});

const { CampaignList } = await import('./CampaignList');

installServer();
afterEach(() => {
  cleanup();
});

/** ADR-0020: lists over 200 rows mount a window. Jsdom has no layout, so the window size is proven in `ListTable.window.browser.test.tsx`. */
const search = (over: Partial<CampaignsSearch> = {}): CampaignsSearch => ({ ...over });
const many = (from: number, count: number, status: Campaign['status']): Campaign[] =>
  Array.from({ length: count }, (_, i) =>
    makeCampaign(`MC-${String(from + i)}`, { status, name: `Windowed ${String(from + i)}` }),
  );
const mountedRows = (container: HTMLElement) =>
  container.querySelectorAll('tbody tr[data-campaign]').length;

describe('List view above 200 rows', () => {
  it('flat: counts every row for assistive tech, opens on Enter, keeps Load more', async () => {
    respondWith(() => ({ body: page(many(1, 1000, 'live'), 'c2', 2000) }));
    const user = userEvent.setup();
    const { container } = renderWithQuery(<CampaignList search={search()} />);
    const table = await screen.findByRole('table', { name: 'Campaigns' });
    await waitFor(() => {
      expect(mountedRows(container)).toBeGreaterThan(0);
    });
    // jsdom has no layout, so which rows are in the window is not fixed: use the first mounted one.
    const row = container.querySelector('tbody tr[data-campaign]') as HTMLElement;
    const key = row.getAttribute('data-campaign') ?? '';
    const index = Number(row.getAttribute('data-index'));
    expect(table).toHaveAttribute('aria-rowcount', '1001');
    expect(row).toHaveAttribute('aria-rowindex', String(index + 2));
    expect(screen.getByRole('button', { name: 'Load more' })).toBeVisible();
    row.focus();
    await user.keyboard('{Enter}');
    expect(navigate).toHaveBeenCalledWith({ to: '/campaigns/$key', params: { key } });
  });

  it('grouped: flattens headings and rows into one stream and keeps the first heading', async () => {
    respondWith(() => ({
      body: {
        groups: [
          { key: 'live', count: 500, items: many(1, 500, 'live'), next_cursor: null },
          { key: 'paused', count: 500, items: many(501, 500, 'paused'), next_cursor: null },
        ],
      },
    }));
    const user = userEvent.setup();
    const { container } = renderWithQuery(<CampaignList search={search({ group: 'status' })} />);
    const table = await screen.findByRole('table', { name: 'Campaigns' });
    await waitFor(() => {
      expect(mountedRows(container)).toBeGreaterThan(0);
    });
    const row = container.querySelector('tbody tr[data-campaign]') as HTMLElement;
    const key = row.getAttribute('data-campaign') ?? '';
    expect(table).toHaveAttribute('aria-rowcount', '1003');
    const headings = [...container.querySelectorAll('[data-group-heading]')];
    expect(headings.length).toBeGreaterThan(0);
    expect(headings[0]?.textContent.replace(/\s+/g, ' ').trim()).toBe('Live 500');
    await user.click(row);
    expect(navigate).toHaveBeenCalledWith({ to: '/campaigns/$key', params: { key } });
  });
});
