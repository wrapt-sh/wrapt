import { render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { groupRows } from '../list-model';
import type { Campaign } from '../types';
import { ListTable } from './ListView';

/*
 * ADR-0020 in real Chromium, where rows have layout: a list over 200 rows mounts a window, however
 * many campaigns it holds, and still counts every row for assistive tech. Jsdom has no layout, so
 * `ListView.window.test.tsx` covers what does not depend on it. Fictional data only.
 */

const BOUND = 120;

const campaign = (n: number, status: Campaign['status']): Campaign =>
  ({
    key: `MC-${String(n)}`,
    id: `id-${String(n)}`,
    version: 1,
    slug: `mc-${String(n)}`,
    name: `Windowed ${String(n)}`,
    type: 'paid_ads',
    status,
    owner: { id: 'u-sofia', name: 'Sofia Reyes', handle: '@sreyes' },
    team: [],
    visibility: 'org',
    start: '2026-10-06',
    end: '2026-11-20',
    budget_planned: { amount_minor: 250000, currency: 'USD' },
    spend_total: null,
    audience: '',
    channels: [],
    description: null,
    links: [],
    template_id: null,
    launched_at: null,
    stopped_at: null,
    stop: null,
    paused_note: null,
    closed_at: null,
    verdict: null,
    goal: null,
    not_trackable_reason: null,
    allowed_actions: [],
    created_at: '2026-10-01T09:00:00Z',
    updated_at: '2026-10-01T09:00:00Z',
  }) as unknown as Campaign;

const many = (from: number, count: number, status: Campaign['status']) =>
  Array.from({ length: count }, (_, i) => campaign(from + i, status));
const mounted = (container: HTMLElement) =>
  container.querySelectorAll('tbody tr[data-campaign]').length;

describe('List table above 200 rows', () => {
  it('flat: mounts a window of the 1,000 rows and counts every row', async () => {
    const onOpen = vi.fn();
    const { container } = render(
      <ListTable
        groups={groupRows(many(1, 1000, 'live'), undefined)}
        group={undefined}
        empty={false}
        onOpen={onOpen}
      />,
    );
    const table = await screen.findByRole('table', { name: 'Campaigns' });
    expect(mounted(container)).toBeGreaterThan(0);
    expect(mounted(container)).toBeLessThan(BOUND);
    expect(table).toHaveAttribute('aria-rowcount', '1001');
    expect(container.querySelector('[data-table-spacer]')).not.toBeNull();
  });

  it('grouped: one window over headings and rows, with the first heading kept', async () => {
    const rows = [...many(1, 500, 'live'), ...many(501, 500, 'paused')];
    const { container } = render(
      <ListTable
        groups={groupRows(rows, 'status')}
        group="status"
        empty={false}
        onOpen={vi.fn()}
      />,
    );
    const table = await screen.findByRole('table', { name: 'Campaigns' });
    expect(mounted(container)).toBeGreaterThan(0);
    expect(mounted(container)).toBeLessThan(BOUND);
    expect(table).toHaveAttribute('aria-rowcount', '1003');
    expect(container.querySelector('[data-group-heading="live"]')).not.toBeNull();
    expect(container.querySelector('[data-group-heading="paused"]')).toBeNull();
  });
});
