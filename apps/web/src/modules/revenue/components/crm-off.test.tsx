import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { ReactElement, ReactNode } from 'react';
import type { RevenueCustomerRef } from '../types';

const mocks = vi.hoisted(() => ({
  asked: [] as string[],
  crm: true,
  /** Whether the contact opens for the reader: always with the CRM, else through another plugin. */
  opens: true,
  fetched: [] as string[],
}));

// The install state of the CRM (PL7) and a data layer that records every read it is asked for.
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  usePluginEnabled: (plugin: string) => {
    mocks.asked.push(plugin);
    return plugin === 'crm' ? mocks.crm : true;
  },
  useContact: (refId: string | undefined) => ({
    opens: refId !== undefined && mocks.opens,
    name: null,
  }),
  EntityLink: ({ refId, children }: { refId: string; children: ReactNode }) => (
    <a href={`/entity/${refId}`}>{children}</a>
  ),
  auxQueryOptions: (a: { name: string }) => ({
    queryKey: ['aux', a.name],
    queryFn: () => {
      mocks.fetched.push(a.name);
      return { items: [] };
    },
  }),
}));

const { CompanyLink } = await import('./LargestMovements');
const { CompanyCombobox } = await import('./settings/CompanyCombobox');

const linked = {
  customer_id: 'cus_1',
  source: 'stripe',
  name: 'Northwind Example',
  company: { key: 'C-4', name: 'Northwind Example' },
} as unknown as RevenueCustomerRef;

function wrap(ui: ReactElement) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(<QueryClientProvider client={client}>{ui}</QueryClientProvider>);
}

beforeEach(() => {
  mocks.asked = [];
  mocks.crm = true;
  mocks.opens = true;
  mocks.fetched = [];
});

describe('Revenue company link with the CRM off (PL7)', () => {
  it('links the company while the CRM is enabled', () => {
    wrap(<CompanyLink customer={linked} />);
    expect(screen.getByRole('link', { name: 'Northwind Example' })).toBeInTheDocument();
    expect(mocks.asked).toContain('crm');
  });

  it('links the name to the panel while the CRM is off and another plugin opens the company', () => {
    mocks.crm = false;
    wrap(<CompanyLink customer={linked} />);
    expect(screen.getByRole('link', { name: 'Northwind Example' })).toBeInTheDocument();
  });

  it('offers no mapping while the CRM is off', () => {
    mocks.crm = false;
    wrap(<CompanyLink customer={{ ...linked, company: null }} />);
    expect(screen.getByText('–')).toBeInTheDocument();
    expect(screen.queryByRole('link')).toBeNull();
  });

  it('shows the name as plain text while the CRM is off and nothing else opens the company', () => {
    mocks.crm = false;
    mocks.opens = false;
    wrap(<CompanyLink customer={linked} />);
    expect(screen.getByText('Northwind Example')).toBeInTheDocument();
    expect(screen.queryByRole('link')).toBeNull();
  });
});

describe('Revenue company search with the CRM off (PL7)', () => {
  it('is disabled and reads no companies while the CRM is not enabled', () => {
    mocks.crm = false;
    wrap(<CompanyCombobox label="Search companies" onPick={vi.fn()} />);
    const box = screen.getByRole<HTMLInputElement>('combobox', { name: 'Search companies' });
    expect(box.disabled).toBe(true);
    expect(box.placeholder).toBe('The CRM is not enabled');
    expect(mocks.fetched).toEqual([]);
  });
});
