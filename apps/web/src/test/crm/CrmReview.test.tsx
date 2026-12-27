import { screen, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { seedMockCrmProposals } from '@/mocks/review';
import { runAxe } from '../axe';
import { open, setupCrmWorld } from './harness';

setupCrmWorld();

/** The review queue with the CRM proposals, opened on one of them. */
async function review(key: string) {
  seedMockCrmProposals();
  const view = await open(`/inbox/review?item=${key}`);
  const detail = within(await screen.findByRole('region', { name: 'Proposal detail' }));
  return { view, detail };
}

describe('CRM proposal renderers (P5)', { timeout: 20_000 }, () => {
  it('crm.field shows each field old to new with its source, the quote and the confidence', async () => {
    const { view, detail } = await review('PC-19');
    const frame = within(await detail.findByRole('region', { name: 'Profile change' }));
    const diff = within(await frame.findByRole('region', { name: 'Proposed profile changes' }));
    expect(await frame.findByRole('link', { name: /Kestrel Robotics/ })).toHaveAttribute(
      'href',
      '/r/C-1',
    );
    const row = within(diff.getByRole('row', { name: /Seats/ }));
    expect(row.getByText('60')).toBeVisible();
    expect(row.getByText('85')).toBeVisible();
    expect(row.getByText('LinkedIn: 85 people list sales roles')).toBeVisible();
    expect(row.getByText('85 sales and account staff')).toBeVisible();
    expect(row.getByText('64%')).toBeVisible();
    expect(diff.getByRole('row', { name: /Industry/ })).toHaveTextContent('Logistics');
    expect(await runAxe(view.container)).toEqual([]);
  });

  it('crm.deal_close shows the outcome and the reason', async () => {
    const { detail } = await review('PC-20');
    const close = within(await detail.findByRole('region', { name: 'Deal close' }));
    expect(await close.findByRole('link', { name: /Halcyon Pay/ })).toHaveAttribute(
      'href',
      '/r/C-6',
    );
    expect(close.getByText('Lost', { selector: '[data-slot="pill"], span' })).toBeVisible();
    expect(close.getByText('No budget this year', { selector: 'span' })).toBeVisible();
  });

  it('crm.create shows the company that would be created', async () => {
    const { detail } = await review('PC-21');
    const created = within(await detail.findByRole('region', { name: 'New record' }));
    expect(created.getByText('New company')).toBeVisible();
    const fields = within(created.getByRole('list', { name: 'New company fields' }));
    expect(fields.getByText('Cobalt Works')).toBeVisible();
    expect(fields.getByText('inbound')).toBeVisible();
    expect(fields.getAllByText('cobaltworks.example').length).toBeGreaterThan(0);
  });

  it('the pending crm.field proposal on C-1 is the one the drawer counts', async () => {
    seedMockCrmProposals();
    await open('/crm?peek=C-1');
    const drawer = within(await screen.findByRole('dialog', { name: 'Kestrel Robotics' }));
    expect(await drawer.findByRole('link', { name: '1 to review' })).toBeVisible();
  });
});
