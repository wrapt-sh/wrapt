import { render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { MeetingDetail } from '../types';

const mocks = vi.hoisted(() => ({ asked: [] as string[], crm: true, opens: true }));

// The install state of the CRM (PL7): the SDK hook answers from the test, and records what it was
// asked, so the rail is proven to gate on the `crm` plugin and nothing else.
vi.mock('@/shell/sdk', () => ({
  usePluginEnabled: (plugin: string) => {
    mocks.asked.push(plugin);
    return plugin === 'crm' ? mocks.crm : true;
  },
  useContact: () => ({ opens: mocks.opens, name: null }),
  EntityChip: ({ refId, title }: { refId: string; title?: string }) => (
    <a href={`/entity/${refId}`}>{title}</a>
  ),
}));
vi.mock('../hooks/useMeetingWrites', () => ({
  useMeetingWrites: () => ({
    pending: false,
    notice: null,
    addToCrm: vi.fn(),
    dismissCrm: vi.fn(),
  }),
}));

const { CustomerList } = await import('./CustomerList');

const meeting = {
  key: 'M-41',
  capabilities: { can_decide_crm: true },
  companies: [{ ref: 'C-4', name: 'Northwind Example', primary: true, relationship: 'customer' }],
  crm_suggestions: [{ domain: 'larkspur.example', derived_name: 'Larkspur' }],
} as unknown as MeetingDetail;

beforeEach(() => {
  mocks.asked = [];
  mocks.crm = true;
  mocks.opens = true;
});

describe('Meeting details rail with the CRM off (PL7)', () => {
  it('links the company and offers Add to CRM while the CRM is enabled', () => {
    render(<CustomerList meeting={meeting} />);
    expect(screen.getByRole('link', { name: 'Northwind Example' })).toBeInTheDocument();
    expect(screen.getByRole('group', { name: 'Add to CRM' })).toBeInTheDocument();
    expect(mocks.asked).toContain('crm');
  });

  it('links the company to its panel while the CRM is off and another plugin opens it', () => {
    mocks.crm = false;
    render(<CustomerList meeting={meeting} />);
    expect(screen.getByRole('link', { name: 'Northwind Example' })).toBeInTheDocument();
    expect(screen.queryByRole('group', { name: 'Add to CRM' })).toBeNull();
  });

  it('shows the company as a name and offers no Add to CRM while the CRM is off and nothing else opens it', () => {
    mocks.crm = false;
    mocks.opens = false;
    render(<CustomerList meeting={meeting} />);
    expect(screen.getByText('Northwind Example')).toBeInTheDocument();
    expect(screen.queryByRole('link')).toBeNull();
    expect(screen.queryByRole('group', { name: 'Add to CRM' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Add' })).toBeNull();
  });
});
