import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { ReactElement } from 'react';

const mocks = vi.hoisted(() => ({
  asked: [] as string[],
  crm: true,
  searched: [] as string[],
  entities: [] as string[],
}));

// The install state of the CRM (PL7) and the reads the Company filter would make.
vi.mock('@/shell/sdk', () => ({
  usePluginEnabled: (plugin: string) => {
    mocks.asked.push(plugin);
    return plugin === 'crm' ? mocks.crm : true;
  },
  useEntity: (ref: string) => {
    mocks.entities.push(ref);
    return { data: undefined };
  },
  useProjectSlug: () => 'halcyon',
}));
vi.mock('../hooks/useListSearch', () => ({ useListSearch: () => vi.fn() }));
vi.mock('../requests', () => ({
  seriesListQuery: () => ({ queryKey: ['series'], queryFn: () => [] }),
  companySearchQuery: (q: string) => ({
    queryKey: ['companies', q],
    queryFn: () => {
      mocks.searched.push(q);
      return [];
    },
  }),
}));

const { FiltersMenu, ActiveFilters } = await import('./FiltersMenu');

function wrap(ui: ReactElement) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(<QueryClientProvider client={client}>{ui}</QueryClientProvider>);
}

beforeEach(() => {
  mocks.asked = [];
  mocks.crm = true;
  mocks.searched = [];
  mocks.entities = [];
});

describe('Calls filters with the CRM off (PL7)', () => {
  it('offers the Company filter while the CRM is enabled', async () => {
    wrap(<FiltersMenu search={{}} />);
    await userEvent.setup().click(screen.getByRole('button', { name: /Filters/ }));
    expect(await screen.findByPlaceholderText('Search companies')).toBeInTheDocument();
    expect(mocks.asked).toContain('crm');
  });

  it('hides the Company filter while the CRM is not enabled', async () => {
    mocks.crm = false;
    wrap(<FiltersMenu search={{}} />);
    await userEvent.setup().click(screen.getByRole('button', { name: /Filters/ }));
    expect(await screen.findByText('Only my calls')).toBeInTheDocument();
    expect(screen.queryByPlaceholderText('Search companies')).toBeNull();
    expect(mocks.searched).toEqual([]);
  });

  it('does not look the company up in the CRM for the chip while the CRM is not enabled', () => {
    mocks.crm = false;
    wrap(<ActiveFilters search={{ company: 'C-4' }} />);
    expect(screen.getByRole('button', { name: 'Remove filter Company: a company' })).toBeVisible();
    expect(mocks.entities.filter((ref) => ref !== '')).toEqual([]);
  });
});
