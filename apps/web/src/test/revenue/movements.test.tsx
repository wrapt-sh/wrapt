import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockRevenue } from '@/mocks/revenue';
import { runAxe } from '../axe';
import { open, setupRevenueWorld } from './harness';

setupRevenueWorld();

const panel = (name: string) => screen.findByRole('region', { name });
const cells = (row: HTMLElement) =>
  within(row)
    .getAllByRole('cell')
    .map((c) => c.textContent);

describe('MRR movements tab (DT7c-b S2, mockup vRevenue)', () => {
  it('draws the stacked bars with the net line, the legend and the note', async () => {
    await open('/revenue?tab=movements');
    expect(
      await screen.findByText('Bars show each movement; the dark line is net new MRR'),
    ).toBeVisible();
    const mov = within(await panel('MRR movements'));
    expect(mov.getAllByText('New business').length).toBeGreaterThan(0);
    expect(await mov.findByText(/Net new MRR, Nov – Oct: .*last \+\$6,380\./)).toBeVisible();
  });

  it("lists the largest movements with the mockup's columns and words", async () => {
    await open('/revenue?tab=movements');
    const table = within(await panel('Largest movements in October'));
    expect((await table.findAllByRole('columnheader')).map((h) => h.textContent)).toEqual([
      'Date',
      'Customer',
      'Movement',
      'MRR change',
      'Detail',
      'Billing',
      'Linked',
    ]);
    expect(table.getByText('10 of 10 · linked to the CRM')).toBeVisible();
    const rows = table.getAllByRole('row').slice(1);
    expect(cells(rows[0] as HTMLElement)).toEqual([
      'Oct 8',
      'Quillstack',
      'New business',
      '+$1,800',
      '$0 → $1,800 MRR',
      'Monthly',
      'Quillstack',
    ]);
    const churn = rows.find((r) => within(r).queryByText('Orchard Mobile'));
    expect(cells(churn as HTMLElement)).toEqual([
      'Oct 12',
      'Orchard Mobile',
      'Churn',
      '−$540',
      '$540 → $0 MRR · Payment stopped',
      'Monthly',
      'Unmapped → map',
    ]);
    expect(within(churn as HTMLElement).getByText('−$540')).toHaveClass('text-bad-ink');
    expect(within(rows[0] as HTMLElement).getByText('+$1,800')).toHaveClass('text-good-ink');
  });

  it('links an unmapped customer to the mapping settings and a mapped one to the company', async () => {
    await open('/revenue?tab=movements');
    const table = within(await panel('Largest movements in October'));
    const link = (await table.findAllByRole('link', { name: 'Unmapped → map' }))[0];
    expect(link?.getAttribute('href')).toContain('/revenue/settings/mapping');
    expect(table.getAllByRole('link', { name: 'Pinecrest Games' })[0]?.getAttribute('href')).toBe(
      '/r/C-11',
    );
  });

  it('opens the activities of a customer when their movement is clicked', async () => {
    const user = userEvent.setup();
    await open('/revenue?tab=movements');
    const table = within(await panel('Largest movements in October'));
    await user.click(await table.findByRole('button', { name: 'Activities of Pinecrest Games' }));
    const drill = within(await panel('Activities: Pinecrest Games'));
    const rows = (await drill.findAllByRole('row')).slice(1);
    expect((await drill.findAllByRole('columnheader')).map((h) => h.textContent)).toEqual([
      'Date',
      'Movement',
      'Before',
      'After',
      'MRR change',
    ]);
    expect(rows.map(cells)).toEqual([
      ['Oct 19', 'Expansion', '$6,500', '$7,500', '+$1,000'],
      ['Sep 22', 'New business', '$0', '$6,500', '+$6,500'],
    ]);
    const asked = mockRevenue.reads.find((r) => r.path.endsWith('/movements/activities'));
    expect(asked?.search.get('customer')).toBe('cus_DT7cpinecrestgames');
    await user.click(drill.getByRole('button', { name: 'Close' }));
    await waitFor(() => {
      expect(screen.queryByRole('region', { name: 'Activities: Pinecrest Games' })).toBeNull();
    });
  });

  it('shows an empty list as such', async () => {
    mockRevenue.largest = [];
    await open('/revenue?tab=movements');
    expect(await screen.findByText('No movements in this period.')).toBeVisible();
  });

  it('says so when the movements cannot be loaded', async () => {
    mockRevenue.failing = ['/api/v1/revenue/movements'];
    await open('/revenue?tab=movements');
    expect(await screen.findByText('The MRR movements could not be loaded.')).toBeVisible();
  });

  it('has no axe violations', async () => {
    const { container } = await open('/revenue?tab=movements');
    await panel('Largest movements in October');
    await screen.findByText(/last \+\$6,380/);
    expect(await runAxe(container)).toEqual([]);
  });
});
