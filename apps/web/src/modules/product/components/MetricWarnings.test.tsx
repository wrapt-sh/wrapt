import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen } from '@testing-library/react';
import type { ReactNode } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { MetricPage } from './MetricPage';
import { MetricsTab } from './MetricsTab';
import { MetricWarnings } from './metric-parts';

const WARNING = {
  code: 'event_deprecated',
  event: 'repo_connected',
  message: 'It reads repo_connected, which is deprecated.',
};
const METRIC = {
  key: 'MET-1',
  name: 'Repo connects',
  namespace: 'acme',
  source: 'product',
  status: 'certified',
  direction: 'increase',
  current_version: 1,
  certified_version: 1,
  pending_version: false,
  owner_id: null,
  tags: [],
  certifications: [],
  sentence: 'Counts repo_connected.',
  yaml: 'slug: repo_connects',
  spec: { grain: 'week', format: 'number' },
  warnings: [WARNING],
};

const answer = (name: string, data: unknown) => ({ queryKey: [name], queryFn: () => data });
vi.mock('../api', () => ({
  catalogMetricQuery: () => ({ queryKey: ['metric'], queryFn: () => Promise.resolve(METRIC) }),
  metricSeriesQuery: () => answer('metricSeriesQuery', Promise.resolve({ series: [], meta: {} })),
  metricUsagesQuery: () => answer('metricUsagesQuery', Promise.resolve({ items: [] })),
  metricVersionsQuery: () => answer('metricVersionsQuery', Promise.resolve({ items: [] })),
  dashboardsQuery: () =>
    answer(
      'dashboardsQuery',
      Promise.resolve({
        default_slug: 'overview',
        items: [
          {
            slug: 'overview',
            namespace: 'acme',
            cards: [{ kind: 'metric', metric_key: 'MET-1' }],
          },
        ],
      }),
    ),
  annotationsQuery: () => answer('annotationsQuery', Promise.resolve({ items: [] })),
  catalogDimensionsQuery: () => answer('catalogDimensionsQuery', Promise.resolve({ items: [] })),
  impactQuery: () => answer('impactQuery', Promise.resolve({ items: [], restricted: [] })),
  changeMetricStatus: vi.fn(),
  invalidateProduct: vi.fn(),
}));
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<object>()),
  useCurrentUser: () => ({ role: 'member', dataClasses: [] }),
  usePeek: () => ({ open: vi.fn() }),
  useShortcut: vi.fn(),
  PersonName: () => null,
}));
vi.mock('@wrapt/charts', () => ({ TimeSeriesChart: () => null, formatCompact: String }));
vi.mock('../use-set-search', () => ({ useSetSearch: () => vi.fn() }));
vi.mock('./ProductFrame', () => ({
  ProductFrame: ({ children }: { children: ReactNode }) => children,
}));
vi.mock('./RefChip', () => ({ RefChip: () => null }));
vi.mock('./AnnotationDrawer', () => ({ AnnotationDrawer: () => null }));
vi.mock('./MetricControls', () => ({ MetricControls: () => null }));
vi.mock('./MetricTabs', () => ({ MetricTabs: () => null }));
vi.mock('./MetricFilters', () => ({ FilterChips: () => null }));
vi.mock('./AnnotationLegend', () => ({ AnnotationLegend: () => null }));
vi.mock('./WhatMoved', () => ({ WhatMoved: () => null }));

const wrap = (node: ReactNode) => (
  <QueryClientProvider client={new QueryClient()}>{node}</QueryClientProvider>
);

describe('event warnings reach the screens (review finding 10, PA-FR-13)', () => {
  it('lists each warning, and nothing when there are none', () => {
    const { rerender } = render(<MetricWarnings warnings={[WARNING]} />);
    expect(screen.getByRole('list', { name: 'Warnings' }).textContent).toContain('deprecated');
    rerender(<MetricWarnings warnings={[]} />);
    expect(screen.queryByRole('list', { name: 'Warnings' })).toBeNull();
  });

  it('shows them on the metric page', async () => {
    render(wrap(<MetricPage metricKey="MET-1" />));
    const list = await screen.findByRole('list', { name: 'Warnings' });
    expect(list.textContent).toContain(WARNING.message);
  });

  it('shows them on the dashboard for the selected metric', async () => {
    render(wrap(<MetricsTab search={{} as never} />));
    const list = await screen.findByRole('list', { name: 'Warnings' });
    expect(list.textContent).toContain(WARNING.message);
  });
});
