import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockCrm } from '@/mocks/crm';
import { seedMockCrmInbox } from '@/mocks/inbox';
import { runAxe } from '../axe';
import { open, setupCrmWorld, writesTo } from './harness';

setupCrmWorld();

/** The Inbox with Maya's three CRM items. */
async function inbox() {
  seedMockCrmInbox();
  const view = await open('/inbox');
  await screen.findByText('Add cobaltworks.example to the CRM?');
  return view;
}

/** The part of the page that holds an item: the title's grid cell. */
const cell = (title: string) => {
  const found = screen.getByText(title).closest('[role="gridcell"], li, tr, [data-item]');
  if (!(found instanceof HTMLElement)) throw new Error(`no cell for ${title}`);
  return within(found);
};

describe('CRM Inbox renderers (P5)', { timeout: 20_000 }, () => {
  it('crm.deal_assigned links the deal by its company name, with the stage glyph', async () => {
    await inbox();
    const row = cell('You were assigned D-5');
    const chip = await row.findByRole('link', { name: /Mosaic Retail/ });
    expect(chip).toHaveAttribute('href', '/r/D-5');
    expect(await within(chip).findByRole('img', { name: 'Contacted' })).toBeVisible();
    expect(row.getByRole('link', { name: 'Open deal' })).toHaveAttribute('href', '/crm/deals/D-5');
  });

  it('crm.no_next_action names the deal and what is missing', async () => {
    await inbox();
    const row = cell('D-2 has no next action');
    expect(await row.findByRole('link', { name: /Tessellate AI/ })).toHaveAttribute(
      'href',
      '/r/D-2',
    );
    expect(row.getByText(/Plan the next follow-up/)).toBeVisible();
  });

  it('crm.company_suggested shows the derived name, the domain and the call', async () => {
    await inbox();
    const row = cell('Add cobaltworks.example to the CRM?');
    expect(await row.findByText('Cobalt Works')).toBeVisible();
    expect(row.getByText('cobaltworks.example')).toBeVisible();
    expect(row.getByRole('button', { name: 'Add' })).toBeEnabled();
    expect(row.getByRole('button', { name: 'Not relevant' })).toBeEnabled();
  });

  it('Add creates the company from the suggestion and says so', async () => {
    const user = userEvent.setup();
    await inbox();
    const row = cell('Add cobaltworks.example to the CRM?');
    await user.click(await row.findByRole('button', { name: 'Add' }));
    expect(await row.findByText('Added to the CRM')).toBeVisible();
    await waitFor(() => {
      expect(writesTo('suggestions/cobaltworks.example:add')).toHaveLength(1);
    });
    expect(mockCrm.companies.some((c) => c.name === 'Cobalt Works')).toBe(true);
    expect(row.queryByRole('button', { name: 'Not relevant' })).toBeNull();
  });

  it('Not relevant ignores the domain and creates nothing', async () => {
    const user = userEvent.setup();
    const before = mockCrm.companies.length;
    await inbox();
    const row = cell('Add cobaltworks.example to the CRM?');
    await user.click(await row.findByRole('button', { name: 'Not relevant' }));
    expect(await row.findByText('Marked not relevant')).toBeVisible();
    await waitFor(() => {
      expect(mockCrm.suggestions.find((x) => x.domain === 'cobaltworks.example')?.state).toBe(
        'ignored',
      );
    });
    expect(mockCrm.companies).toHaveLength(before);
  });

  it('crm.signal names the company and opens it', async () => {
    await inbox();
    const row = cell('Kestrel Robotics: 4 pricing page visits this week');
    expect(await row.findByRole('link', { name: /Kestrel Robotics/ })).toHaveAttribute(
      'href',
      '/r/C-1',
    );
    expect(row.getByRole('link', { name: 'Open company' })).toHaveAttribute(
      'href',
      '/crm/companies/C-1',
    );
  });

  it('crm.signal_folded opens the Signals tab', async () => {
    await inbox();
    const row = cell('2 more signals today');
    expect(row.getByRole('link', { name: 'Open signals' })).toHaveAttribute('href', '/crm/signals');
  });

  it('has no accessibility violations', async () => {
    const view = await inbox();
    await cell('Add cobaltworks.example to the CRM?').findByText('Cobalt Works');
    expect(await runAxe(view.container)).toEqual([]);
  });
});
