import { cleanup, render, screen, within } from '@testing-library/react';
import type { ReactNode } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { OtherCurrencyRows } from '../types';
import { runAxe } from './test-kit';

vi.mock('@/shell/sdk', () => {
  return {
    Panel: ({ title, note, children }: { title: string; note?: string; children: ReactNode }) => (
      <section aria-label={title}>
        <h3>{title}</h3>
        {note ? <span>{note}</span> : null}
        {children}
      </section>
    ),
    // The real chip is itself a link; a wrapper around it would nest anchors.
    EntityChip: ({ refId, title }: { refId: string; title?: string }) => (
      <a href={`/r/${refId}`}>{title ? `${refId} ${title}` : refId}</a>
    ),
  };
});

const { CurrencyMismatchList } = await import('./CurrencyMismatchList');

afterEach(cleanup);

const ROWS: OtherCurrencyRows = {
  campaigns: [
    { key: 'MC-5', name: 'Meetup series', budget: { amount_minor: 45000, currency: 'GBP' } },
  ],
  spend: [
    {
      campaign_key: 'MC-2',
      spend_id: 's-1',
      date: '2026-10-09',
      amount: { amount_minor: 120000, currency: 'EUR' },
    },
    {
      campaign_key: 'MC-5',
      spend_id: 's-2',
      date: '2026-10-16',
      amount: { amount_minor: 45000, currency: 'GBP' },
    },
  ],
  truncated: false,
};

describe('CurrencyMismatchList', () => {
  it('shows nothing for a non-admin, where the server sends null', () => {
    const { container } = render(<CurrencyMismatchList rows={null} />);
    expect(container).toBeEmptyDOMElement();
  });

  it('has one link per row, never a link inside a link', () => {
    render(<CurrencyMismatchList rows={ROWS} />);
    expect(document.querySelectorAll('a a')).toHaveLength(0);
  });

  it('lists budgets and spend rows with their own amounts, linked by key and name', () => {
    render(<CurrencyMismatchList rows={ROWS} />);
    expect(screen.getByText('3 excluded from totals')).toBeInTheDocument();
    const rows = screen.getAllByRole('row').slice(1);
    expect(rows).toHaveLength(3);
    const budget = within(rows[0] as HTMLElement);
    expect(budget.getByRole('link', { name: 'MC-5 Meetup series' })).toHaveAttribute(
      'href',
      '/r/MC-5',
    );
    expect(budget.getByText('Planned budget')).toBeInTheDocument();
    expect(budget.getByText('£450')).toBeInTheDocument();
    const spend = within(rows[1] as HTMLElement);
    expect(spend.getByRole('link', { name: 'MC-2' })).toBeInTheDocument();
    expect(spend.getByText('€1,200')).toBeInTheDocument();
    expect(spend.getByText('EUR')).toBeInTheDocument();
    expect(spend.getByText('Oct 9')).toBeInTheDocument();
    // A spend row of a campaign that is also in the list shows its name.
    expect(
      within(rows[2] as HTMLElement).getByRole('link', { name: 'MC-5 Meetup series' }),
    ).toBeInTheDocument();
    expect(screen.queryByRole('note')).toBeNull();
  });

  it('says there is nothing to fix with an empty list', () => {
    render(<CurrencyMismatchList rows={{ campaigns: [], spend: [], truncated: false }} />);
    expect(screen.getByText('No rows in another currency.')).toBeInTheDocument();
    expect(screen.getByText('0 excluded from totals')).toBeInTheDocument();
  });

  it('notes that the list is cut at 200 campaigns and 200 spend rows', () => {
    render(<CurrencyMismatchList rows={{ ...ROWS, truncated: true }} />);
    expect(screen.getByRole('note')).toHaveTextContent(
      'Showing the first 200 campaigns and 200 spend rows only.',
    );
    expect(screen.getByText('3+ excluded from totals')).toBeInTheDocument();
  });

  it('has no serious axe violations', async () => {
    const { container } = render(<CurrencyMismatchList rows={ROWS} />);
    expect(await runAxe(container)).toEqual([]);
  });
});
