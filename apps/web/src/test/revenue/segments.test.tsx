import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockRevenue } from '@/mocks/revenue';
import { runAxe } from '../axe';
import { open, setupRevenueWorld } from './harness';

setupRevenueWorld();

/** A panel once its content has loaded (the loading panel has the same name). */
const panel = async (name: string) => {
  if (name === 'Saved segments') await screen.findByRole('columnheader', { name: 'Filters' });
  else await screen.findByRole('textbox', { name: 'Segment name' });
  return screen.getByRole('region', { name });
};
const dataRows = (table: HTMLElement) => within(table).getAllByRole('row').slice(1);
const cells = (row: HTMLElement) =>
  within(row)
    .getAllByRole('cell')
    .map((c) => c.textContent);
const TEAM_ANNUAL = '00000000-0000-7000-8000-000000000901';

describe('Segments tab (DT7c-b S3, PRD-09 REV-FR-14)', () => {
  it('lists the saved segments by name with their filters in words', async () => {
    await open('/revenue?tab=segments');
    const list = await panel('Saved segments');
    const rows = dataRows(list);
    expect(rows.map((r) => cells(r).slice(0, 2))).toEqual([
      ['Team annual', 'Plan Team · Annual'],
      ['Unmapped customers', 'Unmapped'],
    ]);
  });

  it('saves a segment with the form and lists it', async () => {
    const user = userEvent.setup();
    await open('/revenue?tab=segments');
    const form = within(await panel('New segment'));
    await user.type(form.getByRole('textbox', { name: 'Segment name' }), 'Big teams');
    await user.selectOptions(form.getByRole('combobox', { name: 'Plan' }), 'Team');
    await user.type(form.getByRole('spinbutton', { name: 'Seats from' }), '20');
    await user.type(form.getByRole('spinbutton', { name: 'MRR from ($)' }), '1000');
    await user.click(form.getByRole('button', { name: 'Save segment' }));
    const row = await screen.findByRole('row', { name: /Big teams/ });
    expect(cells(row)[1]).toBe('Plan Team · Seats ≥ 20 · MRR ≥ $1,000');
    const created = mockRevenue.segments.find((s) => s.name === 'Big teams');
    expect(created?.filter).toEqual({ plan: 'Team', seats_min: 20, mrr_min: 100_000 });
    expect(form.getByRole('textbox', { name: 'Segment name' })).toHaveValue('');
  });

  it('will not save a segment without a name', async () => {
    const user = userEvent.setup();
    await open('/revenue?tab=segments');
    const form = within(await panel('New segment'));
    expect(form.getByRole('button', { name: 'Save segment' })).toBeDisabled();
    await user.type(form.getByRole('textbox', { name: 'Segment name' }), '   ');
    expect(form.getByRole('button', { name: 'Save segment' })).toBeDisabled();
  });

  it('applies a segment: the Customers tab with ?segment= and the list filtered by it', async () => {
    const user = userEvent.setup();
    const { router } = await open('/revenue?tab=segments');
    const row = await screen.findByRole('row', { name: /Team annual/ });
    await user.click(within(row).getByRole('button', { name: 'Apply' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({
        tab: 'customers',
        segment: TEAM_ANNUAL,
      });
    });
    await screen.findByRole('columnheader', { name: 'Plan' });
    const table = screen.getByRole('region', { name: 'Customers by MRR' });
    await waitFor(() => {
      expect(dataRows(table)).toHaveLength(2);
    });
    expect(
      mockRevenue.reads.some(
        (r) => r.path.endsWith('/revenue/customers') && r.search.get('segment') === TEAM_ANNUAL,
      ),
    ).toBe(true);
  });

  it('shows saved segments as chips on the Customers tab, applying and clearing one', async () => {
    const user = userEvent.setup();
    const { router } = await open('/revenue?tab=customers');
    await screen.findByRole('columnheader', { name: 'Plan' });
    const chips = await screen.findByRole('group', { name: 'Saved segments' });
    expect(
      within(chips)
        .getAllByRole('button')
        .map((b) => b.textContent),
    ).toEqual(['Team annual', 'Unmapped customers']);
    await user.click(within(chips).getByRole('button', { name: 'Unmapped customers' }));
    await waitFor(() => {
      expect(dataRows(screen.getByRole('region', { name: 'Customers by MRR' }))).toHaveLength(5);
    });
    expect(within(chips).getByRole('button', { name: 'Unmapped customers' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    await user.click(within(chips).getByRole('button', { name: 'Unmapped customers' }));
    await waitFor(() => {
      expect(router.state.location.search).not.toHaveProperty('segment');
    });
    await waitFor(() => {
      expect(dataRows(screen.getByRole('region', { name: 'Customers by MRR' }))).toHaveLength(8);
    });
  });

  it('sends the segment with the largest movements too', async () => {
    await open(`/revenue?tab=movements&segment=${TEAM_ANNUAL}`);
    await waitFor(() => {
      expect(
        mockRevenue.reads.some(
          (r) => r.path.endsWith('/movements/largest') && r.search.get('segment') === TEAM_ANNUAL,
        ),
      ).toBe(true);
    });
  });

  it('renames a segment', async () => {
    const user = userEvent.setup();
    await open('/revenue?tab=segments');
    const row = await screen.findByRole('row', { name: /Team annual/ });
    await user.click(within(row).getByRole('button', { name: 'Rename' }));
    const input = await screen.findByRole('textbox', { name: 'Rename Team annual' });
    await user.clear(input);
    await user.type(input, 'Annual teams{Enter}');
    expect(await screen.findByRole('row', { name: /Annual teams/ })).toBeVisible();
    expect(mockRevenue.segments.find((s) => s.id === TEAM_ANNUAL)?.name).toBe('Annual teams');
    expect(mockRevenue.segments.find((s) => s.id === TEAM_ANNUAL)?.version).toBe(2);
  });

  it('deletes a segment', async () => {
    const user = userEvent.setup();
    await open('/revenue?tab=segments');
    const row = await screen.findByRole('row', { name: /Unmapped customers/ });
    await user.click(within(row).getByRole('button', { name: 'Delete' }));
    await waitFor(() => {
      expect(screen.queryByRole('row', { name: /Unmapped customers/ })).toBeNull();
    });
    expect(mockRevenue.segments).toHaveLength(1);
  });

  it('says so when there are no segments', async () => {
    mockRevenue.segments = [];
    await open('/revenue?tab=segments');
    expect(await screen.findByText('No saved segments yet.')).toBeVisible();
  });

  it('reports a failed read', async () => {
    mockRevenue.failing.push('/api/v1/revenue/segments');
    await open('/revenue?tab=segments');
    expect(await screen.findByText('The segments could not be loaded.')).toBeVisible();
  });

  it('has no accessibility violations', async () => {
    const { container } = await open('/revenue?tab=segments');
    await panel('Saved segments');
    expect(await runAxe(container)).toEqual([]);
  });
});
