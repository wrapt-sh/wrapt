import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockRevenue } from '@/mocks/revenue';
import { runAxe } from '../axe';
import { open, setupRevenueWorld } from './harness';

setupRevenueWorld();

const panel = (name: string) => screen.findByRole('region', { name });
const rowOf = (grid: HTMLElement, label: string) =>
  within(grid)
    .getAllByRole('row')
    .find((r) => within(r).queryByRole('rowheader', { name: label }));

describe('Cohorts tab (DT7c-b S3, mockup vRevenue)', () => {
  it('draws the heat grid with the cohort, its new MRR and one cell per month', async () => {
    await open('/revenue?tab=cohorts');
    const grid = within(await panel('Retention by first-payment cohort'));
    const table = await grid.findByRole('table', { name: 'Retention by first-payment cohort' });
    expect(
      within(table)
        .getAllByRole('columnheader')
        .map((h) => h.textContent),
    ).toEqual(['', 'New MRR', 'Month 0', 'Month 1', 'Month 2', 'Month 3', 'Month 4', 'Month 5']);
    const may = rowOf(table, 'May');
    expect(
      within(may as HTMLElement)
        .getAllByRole('cell')
        .map((c) => c.textContent),
    ).toEqual(['$2,300', '100%', '97%', '104%', '109%', '112%', '115%']);
    const oct = rowOf(table, 'Oct');
    expect(within(oct as HTMLElement).getAllByRole('cell')).toHaveLength(2);
    expect(within(table).getByTitle('Jun cohort, month 1: 95% of starting MRR')).toBeVisible();
  });

  it('shades a cell by the mockup formula and turns the text white from 106 %', async () => {
    await open('/revenue?tab=cohorts');
    const table = await screen.findByRole('table', { name: 'Retention by first-payment cohort' });
    const low = within(table).getByTitle('May cohort, month 1: 97% of starting MRR');
    expect(low).toHaveAttribute('data-heat', '29');
    expect(low).not.toHaveAttribute('data-ink', 'light');
    const high = within(table).getByTitle('May cohort, month 5: 115% of starting MRR');
    expect(high).toHaveAttribute('data-heat', '86');
    expect(high).toHaveAttribute('data-ink', 'light');
  });

  it('switches between revenue and customer retention without another read', async () => {
    const user = userEvent.setup();
    await open('/revenue?tab=cohorts');
    const grid = within(await panel('Retention by first-payment cohort'));
    await grid.findByRole('table');
    expect(
      grid.getByText(
        'Share of each cohort’s starting MRR still billed in month N. Above 100% means expansion outgrew churn and contraction.',
      ),
    ).toBeVisible();
    const reads = () => mockRevenue.reads.filter((r) => r.path.endsWith('/cohorts')).length;
    const before = reads();
    await user.click(screen.getByRole('button', { name: 'Customer retention' }));
    expect(screen.getByRole('button', { name: 'Customer retention' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    const table = grid.getByRole('table');
    expect(
      within(rowOf(table, 'May') as HTMLElement)
        .getAllByRole('cell')
        .map((c) => c.textContent),
    ).toEqual(['$2,300', '100%', '93%', '93%', '93%', '90%', '90%']);
    expect(grid.getByTitle('May cohort, month 1: 93% of starting customers')).toBeVisible();
    expect(
      grid.getByText('Share of each cohort’s customers still paying in month N.'),
    ).toBeVisible();
    expect(reads()).toBe(before);
  });

  it('keeps the mode in the URL', async () => {
    const user = userEvent.setup();
    const { router } = await open('/revenue?tab=cohorts');
    await user.click(await screen.findByRole('button', { name: 'Customer retention' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ cohort: 'logo' });
    });
    const again = await open('/revenue?tab=cohorts&cohort=logo');
    expect(
      await within(again.container).findByRole('button', { name: 'Customer retention' }),
    ).toHaveAttribute('aria-pressed', 'true');
  });

  it('shows no cohorts as such', async () => {
    mockRevenue.cohorts = { ...mockRevenue.cohorts, cohorts: [] };
    await open('/revenue?tab=cohorts');
    expect(await screen.findByText('No cohorts yet.')).toBeVisible();
  });

  it('says so when the cohorts cannot be loaded', async () => {
    mockRevenue.failing = ['/api/v1/revenue/cohorts'];
    await open('/revenue?tab=cohorts');
    expect(await screen.findByText('The cohorts could not be loaded.')).toBeVisible();
  });

  it('has no axe violations', async () => {
    const { container } = await open('/revenue?tab=cohorts');
    await panel('Retention by first-payment cohort');
    await screen.findByRole('table', { name: 'Retention by first-payment cohort' });
    expect(await runAxe(container)).toEqual([]);
  });
});
