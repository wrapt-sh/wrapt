import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { fieldsQuery } from '../api';
import type { Company, CustomFieldDefinition } from '../types';
import { CompanyProfile } from './CompanyProfile';

/** The "existing customer" row of the company profile. */
const definition = (key: string, label: string): CustomFieldDefinition => ({
  entity: 'company',
  key,
  label,
  type: 'checkbox',
  options: {},
  position: 7,
  required: false,
});

const CUSTOMER = definition('existing_customer', 'Existing customer');

interface Shape {
  custom?: Record<string, unknown>;
  customerOf?: string[];
}

/** Only what the profile reads: `custom`, `fields`, `summary` and `accounts`. */
const companyOf = ({ custom = {}, customerOf }: Shape): Company =>
  ({
    key: 'C-1',
    name: 'Kestrel Robotics',
    custom,
    fields: {},
    accounts: [],
    ...(customerOf ? { summary: { customer_of: customerOf } } : {}),
  }) as unknown as Company;

function renderProfile(definitions: CustomFieldDefinition[], shape: Shape) {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, staleTime: Infinity } },
  });
  client.setQueryData(fieldsQuery('company').queryKey, definitions);
  render(
    <QueryClientProvider client={client}>
      <CompanyProfile company={companyOf(shape)} />
    </QueryClientProvider>,
  );
}

const valueOf = (label: string) => screen.getByText(label).nextElementSibling as HTMLElement;

describe('CompanyProfile: the customer row', () => {
  it('shows "Existing customer", Yes when any source says the company pays', () => {
    renderProfile([CUSTOMER], { customerOf: ['Stripe'] });
    expect(valueOf('Existing customer')).toHaveTextContent(/^Yes/);
  });

  it('reads Yes from the stored flag', () => {
    renderProfile([CUSTOMER], { custom: { existing_customer: true } });
    expect(valueOf('Existing customer')).toHaveTextContent(/^Yes/);
  });

  it('reads No with an empty customer_of and no flag', () => {
    renderProfile([CUSTOMER], { customerOf: [] });
    expect(valueOf('Existing customer')).toHaveTextContent(/^No/);
  });

  it('keeps the stored flag of a peeked company while the definitions have no customer key', () => {
    // A peek of a company of another project: this page's project has no such definition.
    renderProfile([], { custom: { existing_customer: true } });
    expect(valueOf('Existing customer')).toHaveTextContent(/^Yes/);
  });

  it('keeps the stored flag while the definitions are still loading', () => {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <QueryClientProvider client={client}>
        <CompanyProfile company={companyOf({ custom: { existing_customer: true } })} />
      </QueryClientProvider>,
    );
    expect(valueOf('Existing customer')).toHaveTextContent(/^Yes/);
  });
});
