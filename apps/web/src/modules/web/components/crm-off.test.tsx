import { render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { CompanyFilters } from '../api';
import type { CompanyVisitRow } from '../types';

const mocks = vi.hoisted(() => ({ asked: [] as string[], crm: true, entities: [] as string[] }));

// The install state of the CRM (PL7): the SDK hook answers from the test and records what it was
// asked; the entity lookup and the chip are recorded stubs, so a lookup or a link is visible.
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  usePluginEnabled: (plugin: string) => {
    mocks.asked.push(plugin);
    return plugin === 'crm' ? mocks.crm : true;
  },
  useEntity: (ref: string) => {
    mocks.entities.push(ref);
    return { data: undefined };
  },
  EntityChip: ({ refId, title }: { refId: string; title?: string }) => (
    <a href={`/entity/${refId}`}>{title ?? refId}</a>
  ),
  usePeek: () => ({ open: vi.fn() }),
}));

const { CrmChip } = await import('./CompanyChip');
const { CrmCell } = await import('./CompanyCells');
const { withoutHiddenFilters } = await import('./Companies');

const linked = {
  domain: 'northwind.example',
  company: { key: 'C-4', name: 'Northwind Example', stage: { label: 'Inbound' } },
} as unknown as CompanyVisitRow;
const unlinked = { domain: 'larkspur.example', company: null } as unknown as CompanyVisitRow;
const add = { known: {}, busy: null, add: vi.fn() };

beforeEach(() => {
  mocks.asked = [];
  mocks.crm = true;
  mocks.entities = [];
});

describe('Web CRM chip and cell with the CRM off (PL7)', () => {
  it('draws the chip and the stage while the CRM is enabled', () => {
    render(<CrmCell row={linked} canAdd add={add} />);
    expect(screen.getByRole('link', { name: 'Northwind Example' })).toBeInTheDocument();
    expect(screen.getByText('Inbound')).toBeInTheDocument();
    expect(mocks.asked).toContain('crm');
  });

  it('offers Add to CRM for an unlinked company while the CRM is enabled', () => {
    render(<CrmCell row={unlinked} canAdd add={add} />);
    expect(screen.getByRole('button', { name: /Add to CRM/ })).toBeInTheDocument();
  });

  it('draws no chip, no stage and no Add to CRM while the CRM is not enabled', () => {
    mocks.crm = false;
    const { container } = render(
      <>
        <CrmCell row={linked} canAdd add={add} />
        <CrmCell row={unlinked} canAdd add={add} />
      </>,
    );
    expect(container).toBeEmptyDOMElement();
  });

  it('links to no CRM page and looks nothing up while the CRM is not enabled', () => {
    mocks.crm = false;
    const { container } = render(<CrmChip refId="P-9" />);
    expect(container).toBeEmptyDOMElement();
    expect(mocks.entities.filter((ref) => ref !== '')).toEqual([]);
  });

  it('looks the entity up only when the caller passed no title', () => {
    render(<CrmChip refId="P-9" title="Ada Example" />);
    expect(mocks.entities.filter((ref) => ref !== '')).toEqual([]);
    render(<CrmChip refId="P-9" />);
    expect(mocks.entities.filter((ref) => ref !== '')).toEqual(['P-9']);
  });

  it('ignores a saved crm filter while the CRM is not enabled and keeps it while enabled', () => {
    const saved: CompanyFilters = { identified: 'identified', crm: 'in' };
    expect(withoutHiddenFilters(saved, false)).toEqual({
      identified: 'identified',
      crm: undefined,
    });
    expect(withoutHiddenFilters(saved, true)).toBe(saved);
  });
});
