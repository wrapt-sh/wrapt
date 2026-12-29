import { render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { ReactNode } from 'react';

const mocks = vi.hoisted(() => ({ opens: true }));

// Whether the contact opens for the reader: always with the CRM, else through another plugin.
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  useContact: () => ({ opens: mocks.opens, name: null }),
  EntityLink: ({ refId, children }: { refId: string; children: ReactNode }) => (
    <a href={`/entity/${refId}`}>{children}</a>
  ),
}));

const { CrmChip } = await import('./CrmChip');

beforeEach(() => {
  mocks.opens = true;
});

describe('Product company chip', () => {
  it('links the company when it opens: in the CRM, or in its panel while the CRM is off', () => {
    render(<CrmChip refId="C-4" title="Northwind Example" />);
    expect(screen.getByRole('link', { name: 'Northwind Example' })).toBeInTheDocument();
  });

  it('shows the name as text and links to nothing when it does not', () => {
    mocks.opens = false;
    render(<CrmChip refId="C-4" title="Northwind Example" />);
    expect(screen.getByText('Northwind Example')).toBeInTheDocument();
    expect(screen.queryByRole('link')).toBeNull();
  });
});
