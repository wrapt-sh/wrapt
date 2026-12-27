import { render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { ReactNode } from 'react';

const mocks = vi.hoisted(() => ({ asked: [] as string[], crm: true }));

// The install state of the CRM (PL7): the SDK hook answers from the test and records what it was
// asked, so the chip is proven to gate on the `crm` plugin and nothing else.
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  usePluginEnabled: (plugin: string) => {
    mocks.asked.push(plugin);
    return plugin === 'crm' ? mocks.crm : true;
  },
  EntityLink: ({ refId, children }: { refId: string; children: ReactNode }) => (
    <a href={`/entity/${refId}`}>{children}</a>
  ),
}));

const { CrmChip } = await import('./CrmChip');

beforeEach(() => {
  mocks.asked = [];
  mocks.crm = true;
});

describe('Product company chip with the CRM off (PL7)', () => {
  it('links the company while the CRM is enabled', () => {
    render(<CrmChip refId="C-4" title="Northwind Example" />);
    expect(screen.getByRole('link', { name: 'Northwind Example' })).toBeInTheDocument();
    expect(mocks.asked).toContain('crm');
  });

  it('draws nothing and links to nothing while the CRM is not enabled', () => {
    mocks.crm = false;
    const { container } = render(<CrmChip refId="C-4" title="Northwind Example" />);
    expect(container).toBeEmptyDOMElement();
  });
});
