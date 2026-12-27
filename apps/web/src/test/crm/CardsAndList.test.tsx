import { screen, waitFor, within, type BoundFunctions, type queries } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { open, setupCrmWorld, signIn } from './harness';

setupCrmWorld();

const region = (name: string) => screen.getByRole('region', { name, hidden: true });
const cardIn = (column: string, company: string) =>
  within(region(column)).getByRole('group', { name: company, hidden: true });
const sigOf = (card: HTMLElement) => card.querySelector('.sig');

const KESTREL = 'Pricing page 3× and docs quickstart this week, 3 people';
const NORTHWIND = 'Workspace northwind: 31 weekly active users, 212 imports in 7 days';

const table = async (name: string) => within(await screen.findByRole('table', { name }));
const rowOf = (view: BoundFunctions<typeof queries>, name: string) => {
  const found = view
    .getAllByRole('row')
    .slice(1)
    .find((r: HTMLElement) => within(r).queryByText(name) !== null);
  if (!found) throw new Error(`no row for ${name}`);
  return within(found);
};

describe('Board card signal line and MRR (P-D2)', { timeout: 20_000 }, () => {
  it('draws the .sig line of the newest new signal: a dot, the source icon and the text', async () => {
    await open('/crm');
    await screen.findByRole('group', { name: 'Kestrel Robotics' });
    await waitFor(() => {
      expect(sigOf(cardIn('Inbound', 'Kestrel Robotics'))).not.toBeNull();
    });
    const sig = sigOf(cardIn('Inbound', 'Kestrel Robotics')) as HTMLElement;
    expect(sig).toHaveTextContent(KESTREL);
    expect(sig.querySelector('.dot')).not.toBeNull();
    expect(within(sig).getByTestId('signal-icon-web')).toBeInTheDocument();
    // An acknowledged older signal never shows: Driftwood CMS has only an acknowledged one.
    expect(sigOf(cardIn('Inbound', 'Driftwood CMS'))).toBeNull();
    expect(sigOf(cardIn('Pilot', 'Northwind Logistics'))).toHaveTextContent(NORTHWIND);
  });

  it('shows no line after the signal is acknowledged', async () => {
    const { router } = await open('/crm/signals');
    const text = await screen.findByText(KESTREL);
    const row = within(text.closest('li') as HTMLElement);
    await userEvent.click(row.getByRole('button', { name: 'Acknowledge' }));
    await waitFor(() => {
      expect(row.queryByText('New')).toBeNull();
    });
    await router.navigate({ to: '/crm' });
    await screen.findByRole('group', { name: 'Kestrel Robotics' });
    await waitFor(() => {
      expect(sigOf(cardIn('Inbound', 'Kestrel Robotics'))).toBeNull();
    });
    expect(screen.queryByText(KESTREL)).toBeNull();
  });

  it('reads "N paid seats · $X MRR" for a paying company, else the quote line', async () => {
    await open('/crm');
    await screen.findByRole('group', { name: 'Kestrel Robotics' });
    await waitFor(() => {
      expect(
        within(cardIn('Pilot', 'Northwind Logistics')).getByText('24 paid seats · $1,440 MRR'),
      ).toBeInTheDocument();
    });
    expect(
      within(cardIn('Pilot', 'Quillstack')).getByText('30 paid seats · $1,800 MRR'),
    ).toBeInTheDocument();
    expect(
      within(cardIn('Inbound', 'Kestrel Robotics')).getByText('60 seats · $4,800/mo'),
    ).toBeInTheDocument();
  });

  it('shows no MRR to a viewer without the revenue data class', async () => {
    signIn(1);
    await open('/crm');
    await screen.findByRole('group', { name: 'Kestrel Robotics' });
    const card = cardIn('Pilot', 'Northwind Logistics');
    await waitFor(() => {
      expect(within(card).queryByText(/MRR/)).toBeNull();
    });
    expect(card).not.toHaveTextContent(/MRR/);
  });
});

describe('Companies list signals and MRR (P-D2)', { timeout: 20_000 }, () => {
  it('adds the mockup Signals column after Next action, and keeps Last activity at the end', async () => {
    await open('/crm/companies');
    const view = await table('Companies');
    expect(view.getAllByRole('columnheader').map((h) => h.textContent)).toEqual([
      'Company',
      'Stage',
      'Owner',
      'Seats',
      'Value',
      'Use cases',
      'Next action',
      'Signals',
      'Last activity',
    ]);
  });

  it('shows the New pill when the company has new signals, else the total, else nothing', async () => {
    await open('/crm/companies?view=all');
    const view = await table('Companies');
    await view.findByText('Kestrel Robotics');
    const cell = (name: string) => {
      return rowOf(view, name).getAllByRole('cell')[7] as HTMLElement;
    };
    await waitFor(() => {
      expect(within(cell('Kestrel Robotics')).getByText('New')).toBeVisible();
    });
    // Driftwood CMS: one acknowledged signal, so its total in faint text.
    await waitFor(() => {
      expect(cell('Driftwood CMS')).toHaveTextContent('1');
    });
    expect(within(cell('Driftwood CMS')).queryByText('New')).toBeNull();
    expect(within(cell('Driftwood CMS')).getByText('1')).toHaveClass('text-fg-3');
    // No signals: empty.
    expect(cell('Brightline Health')).toBeEmptyDOMElement();
  });

  it('Value reads "$X MRR" for a paying company, else the open deal value from the API', async () => {
    await open('/crm/companies?view=all');
    const view = await table('Companies');
    await view.findByText('Northwind Logistics');
    await waitFor(() => {
      const row = rowOf(view, 'Northwind Logistics');
      expect(row.getByText('$1,440')).toBeVisible();
      expect(row.getByText('MRR')).toHaveClass('text-fg-3');
    });
    const kestrel = rowOf(view, 'Kestrel Robotics');
    expect(kestrel.getByText('$4,800/mo')).toBeVisible();
    expect(kestrel.queryByText('quote')).toBeNull();
    expect(kestrel.queryByText('MRR')).toBeNull();
  });

  it('has the Customers view: the paying and the won companies', async () => {
    const { router } = await open('/crm/companies');
    const view = await table('Companies');
    await view.findByText('Kestrel Robotics');
    await userEvent.click(await screen.findByRole('button', { name: 'Customers' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ view: 'customers' });
    });
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Customers' })).toHaveAttribute(
        'aria-pressed',
        'true',
      );
    });
    await waitFor(() => {
      const names = within(screen.getByRole('table', { name: 'Companies' }))
        .getAllByRole('row')
        .slice(1)
        .map((r) => within(r).getAllByRole('cell')[0]?.textContent ?? '');
      expect(names.some((n) => n.startsWith('Pinecrest Games'))).toBe(true);
      expect(names.some((n) => n.startsWith('Northwind Logistics'))).toBe(true);
      expect(names.some((n) => n.startsWith('Kestrel Robotics'))).toBe(false);
    });
  });

  it('opens straight on ?view=customers', async () => {
    await open('/crm/companies?view=customers');
    const view = await table('Companies');
    await view.findByText('Pinecrest Games');
    expect(screen.getByRole('button', { name: 'Customers' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
  });
});
