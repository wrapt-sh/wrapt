import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockSettings } from '@/mocks/revenue-settings';
import { mockRevenue } from '@/mocks/revenue';
import { runAxe } from '../axe';
import { open, setupRevenueWorld } from './harness';

setupRevenueWorld();

const MAYA = { user: 0 };
/** A member with the revenue data class: reads everything, writes nothing. */
const TOM = { user: 1, dataClasses: ['dc:revenue'] };

const region = async (name: string) => within(await screen.findByRole('region', { name }));
const lastWrite = () => mockSettings.writes[mockSettings.writes.length - 1];
const rowOf = (name: RegExp) => screen.findByRole('row', { name });

describe('Settings: Sources (DT7c-b S4)', () => {
  it('lists the sources with status and last sync', async () => {
    await open('/revenue/settings/sources', MAYA);
    const main = await rowOf(/Main account/);
    expect(within(main).getByText('Active')).toBeVisible();
    expect(within(main).getByText(/acct_DT7cmain/)).toBeVisible();
    expect(await rowOf(/EU account/)).toBeVisible();
    expect(screen.getByRole('columnheader', { name: 'Last pull' })).toBeVisible();
  });

  it('links Connect to the integrations screen', async () => {
    await open('/revenue/settings/sources', MAYA);
    expect(await screen.findByRole('link', { name: 'Connect Stripe' })).toHaveAttribute(
      'href',
      '/admin/integrations',
    );
  });

  it('pauses and resumes a source, showing the result', async () => {
    const user = userEvent.setup();
    await open('/revenue/settings/sources', MAYA);
    const main = await rowOf(/Main account/);
    await user.click(within(main).getByRole('button', { name: 'Pause' }));
    expect(await screen.findByRole('status', { name: 'Result' })).toHaveTextContent(
      'Paused Main account.',
    );
    expect(lastWrite()?.path).toBe('/api/v1/revenue/sources/main:pause');
    const paused = await rowOf(/Main account/);
    expect(within(paused).getByText('Paused')).toBeVisible();
    await user.click(within(paused).getByRole('button', { name: 'Resume' }));
    await waitFor(() => {
      expect(
        within(screen.getByRole('row', { name: /Main account/ })).getByText('Active'),
      ).toBeVisible();
    });
    expect(lastWrite()?.path).toBe('/api/v1/revenue/sources/main:resume');
    expect(screen.getByRole('status', { name: 'Result' })).toHaveTextContent(
      'Resumed Main account.',
    );
  });

  it('pulls now and backfills', async () => {
    const user = userEvent.setup();
    await open('/revenue/settings/sources', MAYA);
    const main = await rowOf(/Main account/);
    await user.click(within(main).getByRole('button', { name: 'Pull now' }));
    expect(await screen.findByText('Pulled Main account.')).toBeVisible();
    expect(lastWrite()?.path).toBe('/api/v1/revenue/sources/main:pull');
    await user.click(within(main).getByRole('button', { name: 'Backfill' }));
    expect(await screen.findByText('Backfill of Main account started.')).toBeVisible();
    expect(lastWrite()).toMatchObject({ path: '/api/v1/revenue/sources/main:backfill', body: {} });
  });

  it('replays a window from the archive', async () => {
    const user = userEvent.setup();
    await open('/revenue/settings/sources', MAYA);
    const main = await rowOf(/Main account/);
    await user.click(within(main).getByRole('button', { name: 'Replay…' }));
    const form = await region('Replay Main account');
    await user.type(form.getByLabelText('From'), '2026-09-01');
    await user.type(form.getByLabelText('To'), '2026-09-30');
    await user.click(form.getByRole('button', { name: 'Replay window' }));
    expect(
      await screen.findByText('Replayed 2026-09-01 to 2026-09-30 of Main account.'),
    ).toBeVisible();
    expect(lastWrite()).toMatchObject({
      path: '/api/v1/revenue/sources/main:replay',
      body: { from: '2026-09-01T00:00:00Z', to: '2026-09-30T23:59:59Z' },
    });
  });

  it('shows a failed action instead of the result', async () => {
    const user = userEvent.setup();
    mockSettings.failNext['/api/v1/revenue/sources/main:pull'] = { status: 409, code: 'conflict' };
    await open('/revenue/settings/sources', MAYA);
    await user.click(within(await rowOf(/Main account/)).getByRole('button', { name: 'Pull now' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Pull now failed for Main account.');
  });

  it('shows a refusal to a member, not an empty page', async () => {
    await open('/revenue/settings/sources', TOM);
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'The sources are visible to revenue admins.',
    );
    expect(screen.queryByRole('button', { name: 'Pause' })).toBeNull();
  });

  it('has no accessibility violations', async () => {
    const { container } = await open('/revenue/settings/sources', MAYA);
    await rowOf(/Main account/);
    expect(await runAxe(container)).toEqual([]);
  });
});

describe('Settings: Methodology (DT7c-b S4)', () => {
  it('lists the variables, the critical tests and the change log', async () => {
    await open('/revenue/settings/methodology', MAYA);
    const vars = await region('Variables');
    expect(await vars.findByRole('row', { name: /churn_grace_days/ })).toHaveTextContent('3');
    expect(vars.getByRole('row', { name: /seat_categories/ })).toHaveTextContent('Team, Pilot');
    const tests = await region('Critical tests');
    expect(tests.getAllByRole('listitem').map((l) => l.textContent)).toEqual([
      'mrr_sums_to_invoices',
      'no_negative_mrr',
      'movements_balance',
    ]);
    const log = await region('Change log');
    expect(log.getAllByRole('listitem')[0]).toHaveTextContent(
      'Grace period for failed payments set to 3 days',
    );
  });

  it('records a change and shows it first', async () => {
    const user = userEvent.setup();
    await open('/revenue/settings/methodology', MAYA);
    const form = await region('Record a change');
    await user.type(form.getByRole('textbox', { name: 'Summary' }), 'Annual plans count monthly');
    await user.click(form.getByRole('button', { name: 'Record change' }));
    const log = await region('Change log');
    await waitFor(() => {
      expect(log.getAllByRole('listitem')[0]).toHaveTextContent('Annual plans count monthly');
    });
    expect(lastWrite()).toMatchObject({
      path: '/api/v1/revenue/methodology/changes',
      body: { summary: 'Annual plans count monthly' },
    });
  });

  it('will not record an empty summary', async () => {
    await open('/revenue/settings/methodology', MAYA);
    const form = await region('Record a change');
    expect(form.getByRole('button', { name: 'Record change' })).toBeDisabled();
  });

  it('is read-only for a member, with the reason', async () => {
    mockRevenue.anyone = true;
    await open('/revenue/settings/methodology', TOM);
    const form = await region('Record a change');
    expect(form.getByRole('textbox', { name: 'Summary' })).toBeDisabled();
    expect(form.getByRole('button', { name: 'Record change' })).toBeDisabled();
    expect(form.getByText(/Only revenue admins record changes/)).toBeVisible();
    expect(await screen.findByRole('row', { name: /churn_grace_days/ })).toBeVisible();
  });

  it('has no accessibility violations', async () => {
    const { container } = await open('/revenue/settings/methodology', MAYA);
    await screen.findByRole('row', { name: /churn_grace_days/ });
    expect(await runAxe(container)).toEqual([]);
  });
});

describe('Settings: Overrides (DT7c-b S4)', () => {
  it('lists price overrides, MRR overrides, exclusions and seat settings', async () => {
    await open('/revenue/settings/overrides', MAYA);
    expect(
      await (await region('Price overrides')).findByRole('row', { name: /price_DT7cLegacyTeam/ }),
    ).toBeVisible();
    const mrr = await region('MRR overrides');
    expect(await mrr.findByRole('row', { name: /sub_DT7cPinecrest/ })).toHaveTextContent('$5,000');
    expect(
      await (await region('Exclusions')).findByRole('row', { name: /@internal\.example/ }),
    ).toBeVisible();
    const seats = await region('Seat settings');
    expect(
      await seats.findByRole('spinbutton', { name: 'Unlimited threshold, Main account' }),
    ).toHaveValue(100);
  });

  it('adds a price override', async () => {
    const user = userEvent.setup();
    await open('/revenue/settings/overrides', MAYA);
    const panel = await region('Price overrides');
    await panel.findByRole('row', { name: /price_DT7cLegacyTeam/ });
    await panel.findByRole('option', { name: 'Main account' });
    await user.type(panel.getByRole('textbox', { name: 'Price id' }), 'price_DT7cPilot');
    await user.type(panel.getByRole('textbox', { name: 'Seat category' }), 'Pilot');
    await user.selectOptions(panel.getByRole('combobox', { name: 'Line kind' }), 'paid_seat');
    await user.click(panel.getByRole('button', { name: 'Add price override' }));
    expect(await panel.findByRole('row', { name: /price_DT7cPilot/ })).toBeVisible();
    expect(lastWrite()?.body).toMatchObject({
      source: 'main',
      price_id: 'price_DT7cPilot',
      override_category: 'Pilot',
      override_kind: 'paid_seat',
    });
  });

  it('shows a duplicate price override inline', async () => {
    const user = userEvent.setup();
    await open('/revenue/settings/overrides', MAYA);
    const panel = await region('Price overrides');
    await panel.findByRole('row', { name: /price_DT7cLegacyTeam/ });
    await panel.findByRole('option', { name: 'Main account' });
    await user.type(panel.getByRole('textbox', { name: 'Price id' }), 'price_DT7cLegacyTeam');
    await user.click(panel.getByRole('button', { name: 'Add price override' }));
    expect(await panel.findByRole('alert')).toHaveTextContent(
      'This price already has an override.',
    );
  });

  async function fillMrr(
    user: ReturnType<typeof userEvent.setup>,
    values: { sub: string; from: string; to?: string },
  ) {
    const panel = await region('MRR overrides');
    await panel.findByRole('row', { name: /sub_DT7cPinecrest/ });
    await panel.findByRole('option', { name: 'Main account' });
    await user.type(panel.getByRole('textbox', { name: 'Subscription id' }), values.sub);
    await user.type(panel.getByRole('spinbutton', { name: 'MRR ($)' }), '4200');
    await user.type(panel.getByLabelText('From'), values.from);
    if (values.to) await user.type(panel.getByLabelText('To (optional)'), values.to);
    await user.type(panel.getByRole('textbox', { name: 'Reason' }), 'Contract signed offline');
    await user.click(panel.getByRole('button', { name: 'Add MRR override' }));
    return panel;
  }

  it('adds an MRR override in cents', async () => {
    const user = userEvent.setup();
    await open('/revenue/settings/overrides', MAYA);
    const panel = await fillMrr(user, { sub: 'sub_DT7cQuarry', from: '2026-10-01' });
    expect(await panel.findByRole('row', { name: /sub_DT7cQuarry/ })).toHaveTextContent('$4,200');
    expect(lastWrite()?.body).toMatchObject({
      source: 'main',
      stripe_subscription_id: 'sub_DT7cQuarry',
      mrr_cents: 420_000,
      effective_from: '2026-10-01T00:00:00Z',
      reason: 'Contract signed offline',
    });
  });

  it('shows an overlapping range as an inline error and keeps the form', async () => {
    const user = userEvent.setup();
    await open('/revenue/settings/overrides', MAYA);
    const panel = await fillMrr(user, {
      sub: 'sub_DT7cPinecrest',
      from: '2026-08-01',
      to: '2026-09-01',
    });
    expect(await panel.findByRole('alert')).toHaveTextContent(
      'An override of this subscription already covers part of that range.',
    );
    expect(panel.getByRole('textbox', { name: 'Subscription id' })).toHaveValue(
      'sub_DT7cPinecrest',
    );
    expect(mockSettings.mrrOverrides).toHaveLength(1);
  });

  it('shows an unknown subscription as an inline error', async () => {
    const user = userEvent.setup();
    await open('/revenue/settings/overrides', MAYA);
    const panel = await fillMrr(user, { sub: 'sub_DT7cNobody', from: '2026-10-01' });
    expect(await panel.findByRole('alert')).toHaveTextContent(
      'Stripe has not reported this subscription for this source.',
    );
  });

  it('adds and deletes an exclusion', async () => {
    const user = userEvent.setup();
    await open('/revenue/settings/overrides', MAYA);
    const panel = await region('Exclusions');
    await panel.findByRole('row', { name: /@internal\.example/ });
    await panel.findByRole('option', { name: 'Main account' });
    await user.type(panel.getByRole('textbox', { name: 'Email pattern' }), '%@staff.example');
    await user.click(panel.getByRole('button', { name: 'Add exclusion' }));
    const row = await panel.findByRole('row', { name: /@staff\.example/ });
    await user.click(within(row).getByRole('button', { name: 'Delete' }));
    await waitFor(() => {
      expect(panel.queryByRole('row', { name: /@staff\.example/ })).toBeNull();
    });
    expect(mockSettings.exclusions).toHaveLength(1);
  });

  it('shows a refused delete (403), not nothing', async () => {
    const user = userEvent.setup();
    await open('/revenue/settings/overrides', MAYA);
    const panel = await region('Exclusions');
    const row = await panel.findByRole('row', { name: /@internal\.example/ });
    const id = mockSettings.exclusions[0]?.id ?? '';
    mockSettings.failNext[`/api/v1/revenue/exclusions/${id}`] = { status: 403, code: 'forbidden' };
    await user.click(within(row).getByRole('button', { name: 'Delete' }));
    expect(await panel.findByRole('alert')).toHaveTextContent(
      'You may not change revenue settings.',
    );
    expect(panel.getByRole('row', { name: /@internal\.example/ })).toBeVisible();
  });

  it('patches the seat settings with If-Match and shows the new version', async () => {
    const user = userEvent.setup();
    await open('/revenue/settings/overrides', MAYA);
    const seats = await region('Seat settings');
    const field = await seats.findByRole('spinbutton', { name: 'Unlimited threshold, EU account' });
    await user.clear(field);
    await user.type(field, '75');
    await user.click(seats.getByRole('button', { name: 'Save EU account' }));
    expect(await seats.findByText('Saved EU account.')).toBeVisible();
    expect(lastWrite()).toMatchObject({
      method: 'PATCH',
      path: '/api/v1/revenue/seat-settings/eu',
      body: { unlimited_free_threshold: 75 },
      ifMatch: '"1"',
    });
    expect(mockSettings.seatSettings['eu']?.version).toBe(2);
  });

  it('says a seat setting changed since it was read (412)', async () => {
    const user = userEvent.setup();
    await open('/revenue/settings/overrides', MAYA);
    const seats = await region('Seat settings');
    const field = await seats.findByRole('spinbutton', {
      name: 'Unlimited threshold, Main account',
    });
    const row = mockSettings.seatSettings['main'];
    if (row) row.version = 5;
    await user.clear(field);
    await user.type(field, '120');
    await user.click(seats.getByRole('button', { name: 'Save Main account' }));
    expect(await seats.findByRole('alert')).toHaveTextContent(
      'The seat settings changed since you opened them. They are reloaded.',
    );
  });

  it('is read-only for a member: lists shown, controls disabled, reason given', async () => {
    mockRevenue.anyone = true;
    await open('/revenue/settings/overrides', TOM);
    const mrr = await region('MRR overrides');
    expect(await mrr.findByRole('row', { name: /sub_DT7cPinecrest/ })).toBeVisible();
    expect(mrr.getByRole('textbox', { name: 'Subscription id' })).toBeDisabled();
    expect(mrr.getByRole('button', { name: 'Add MRR override' })).toBeDisabled();
    expect(mrr.queryByRole('button', { name: 'Delete' })).toBeNull();
    expect(screen.getAllByText(/Only revenue admins change overrides/).length).toBeGreaterThan(0);
    const seats = await region('Seat settings');
    expect(
      await seats.findByRole('spinbutton', { name: 'Unlimited threshold, Main account' }),
    ).toBeDisabled();
  });

  it('says so when a list could not be read', async () => {
    mockRevenue.failing.push('/api/v1/revenue/exclusions');
    await open('/revenue/settings/overrides', MAYA);
    expect(await (await region('Exclusions')).findByRole('alert')).toHaveTextContent(
      'The exclusions could not be loaded.',
    );
  });

  it('has no accessibility violations', async () => {
    const { container } = await open('/revenue/settings/overrides', MAYA);
    await screen.findByRole('row', { name: /price_DT7cLegacyTeam/ });
    await screen.findByRole('spinbutton', { name: 'Unlimited threshold, Main account' });
    expect(await runAxe(container)).toEqual([]);
  });
});

describe('Settings: Mapping (DT7c-b S4)', () => {
  it('lists the unmapped customers by MRR, with names and suggestions, never raw ids', async () => {
    await open('/revenue/settings/mapping', MAYA);
    const queue = await region('Unmapped customers');
    const rows = (await queue.findAllByRole('row')).slice(1);
    expect(rows.map((r) => within(r).getAllByRole('cell')[0]?.textContent)).toEqual([
      'Quarry Labs',
      'Northwind Logistics',
      'Sable Analytics',
      'Tern Robotics',
    ]);
    expect(rows[0]).toHaveTextContent('$1,800');
    expect(rows[0]).toHaveTextContent('Quarry Labs Ltd');
    expect(rows[0]).toHaveTextContent('92%');
    expect(queue.queryByText(/cus_DT7c/)).toBeNull();
    expect(rows[2]).toHaveTextContent('Sable Analytics Inc');
  });

  it('accepts a suggestion and removes the customer from the queue', async () => {
    const user = userEvent.setup();
    await open('/revenue/settings/mapping', MAYA);
    const row = await rowOf(/Quarry Labs/);
    await user.click(within(row).getByRole('button', { name: 'Accept Quarry Labs Ltd' }));
    expect(await screen.findByRole('status', { name: 'Result' })).toHaveTextContent(
      'Linked Quarry Labs to Quarry Labs Ltd.',
    );
    expect(lastWrite()).toMatchObject({
      path: '/api/v1/revenue/customers/main/cus_DT7cquarrylabs:acceptSuggestion',
      body: { suggestion_id: '00000000-0000-7000-8000-000000000841' },
    });
    await waitFor(() => {
      expect(screen.queryByRole('row', { name: /Quarry Labs/ })).toBeNull();
    });
  });

  it('links a customer by hand with the company picker', async () => {
    const user = userEvent.setup();
    await open('/revenue/settings/mapping', MAYA);
    const row = await rowOf(/Northwind Logistics/);
    await user.click(within(row).getByRole('button', { name: 'Link to company' }));
    await user.type(await screen.findByRole('combobox', { name: 'Search companies' }), 'Kestrel');
    await user.click(await screen.findByRole('option', { name: /Kestrel Robotics/ }));
    expect(await screen.findByRole('status', { name: 'Result' })).toHaveTextContent(
      'Linked Northwind Logistics to Kestrel Robotics.',
    );
    expect(lastWrite()).toMatchObject({
      path: '/api/v1/revenue/customers/main/cus_DT7cnorthwindlogistics:link',
      body: { company_key: 'C-1' },
    });
    await waitFor(() => {
      expect(screen.queryByRole('row', { name: /Northwind Logistics/ })).toBeNull();
    });
  });

  it('offers Unlink only for a manual link, not for an automatic one', async () => {
    await open('/revenue/settings/mapping', MAYA);
    const sable = await rowOf(/Sable Analytics/);
    expect(within(sable).queryByRole('button', { name: 'Unlink' })).toBeNull();
    expect(
      within(await rowOf(/Tern Robotics/)).getByRole('button', { name: 'Unlink' }),
    ).toBeVisible();
  });

  it('shows the automatic mapping that remains after removing a manual link', async () => {
    const user = userEvent.setup();
    await open('/revenue/settings/mapping', MAYA);
    const row = await rowOf(/Tern Robotics/);
    await user.click(within(row).getByRole('button', { name: 'Unlink' }));
    expect(
      await screen.findByText(
        'Removed the manual link of Tern Robotics. The automatic mapping remains: account product:acct-tern-auto.',
      ),
    ).toBeVisible();
    expect(lastWrite()?.path).toBe('/api/v1/revenue/customers/main/cus_DT7cternrobotics:unlink');
    const after = await rowOf(/Tern Robotics/);
    expect(within(after).getByText('account product:acct-tern-auto')).toBeVisible();
    // The remaining link is automatic: no Unlink.
    expect(within(after).queryByRole('button', { name: 'Unlink' })).toBeNull();
  });

  it('shows a failed link instead of the result', async () => {
    const user = userEvent.setup();
    mockSettings.failNext['/api/v1/revenue/customers/main/cus_DT7cquarrylabs:acceptSuggestion'] = {
      status: 403,
      code: 'forbidden',
    };
    await open('/revenue/settings/mapping', MAYA);
    await user.click(
      within(await rowOf(/Quarry Labs/)).getByRole('button', { name: 'Accept Quarry Labs Ltd' }),
    );
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'You may not change revenue settings.',
    );
    expect(screen.getByRole('row', { name: /Quarry Labs/ })).toBeVisible();
  });

  it('is read-only for a member', async () => {
    mockRevenue.anyone = true;
    await open('/revenue/settings/mapping', TOM);
    const row = await rowOf(/Quarry Labs/);
    expect(within(row).getByRole('button', { name: 'Accept Quarry Labs Ltd' })).toBeDisabled();
    expect(within(row).getByRole('button', { name: 'Link to company' })).toBeDisabled();
    expect(screen.getByText(/Only revenue admins link customers/)).toBeVisible();
  });

  it('says so when nothing is unmapped', async () => {
    mockSettings.unmapped = [];
    await open('/revenue/settings/mapping', MAYA);
    expect(await screen.findByText('Every customer is mapped.')).toBeVisible();
  });

  it('has no accessibility violations', async () => {
    const { container } = await open('/revenue/settings/mapping', MAYA);
    await rowOf(/Quarry Labs/);
    expect(await runAxe(container)).toEqual([]);
  });
});
