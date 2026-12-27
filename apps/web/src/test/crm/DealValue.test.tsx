import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http } from 'msw';
import { describe, expect, it, beforeEach } from 'vitest';
import { mockCrm, seedMockPricingDemo } from '@/mocks/crm';
import { catalogPriceById, mockPricing, snapshotOf } from '@/mocks/crm-pricing';
import { problem } from '@/mocks/http';
import { request } from '@/mocks/test-helpers';
import { open, server, setProjectCurrency, setupCrmWorld, signIn, writesTo } from './harness';

/*
 * The deal drawer's "Deal value" section (CP2 T3, ADR-0111): the Stripe price picker, the quantity,
 * the "Stripe bills" line, the value with its mark, override and reset, and the weighted value.
 * Verified through the company drawer and through the full company page, and a
 * one-time $2,500 deal through Manual and back to Stripe. Fictional data only.
 */

setupCrmWorld();

beforeEach(() => {
  seedMockPricingDemo();
});

const companyKey = (name: string): string => {
  const found = mockCrm.companies.find((c) => c.name === name);
  if (!found) throw new Error(`no company ${name}`);
  return found.key;
};
const dealOf = (name: string) => {
  const key = companyKey(name);
  const found = mockCrm.deals.find((d) => d.company === key && d.status === 'open');
  if (!found) throw new Error(`no open deal of ${name}`);
  return found;
};

const drawerOf = (name: string) => screen.findByRole('dialog', { name });
/** The "Deal value" section of a company's drawer. */
const sectionOfDrawer = async (name: string) =>
  within(await within(await drawerOf(name)).findByRole('region', { name: 'Deal value' }));
/** The "Deal value" section of the full company page. */
const sectionOfPage = async () => within(await screen.findByRole('region', { name: 'Deal value' }));

interface Section {
  getByText: (text: string, options?: { selector: string }) => HTMLElement;
}

const rowOf = (section: Section, label: string): HTMLElement => {
  const key = section.getByText(label, { selector: 'span' });
  const row = key.nextElementSibling;
  if (!(row instanceof HTMLElement)) throw new Error(`no row after ${label}`);
  return row;
};

let counter = 0;
const key = (): Record<string, string> => ({ 'Idempotency-Key': `dv-${String((counter += 1))}` });
const PIPELINE = 'crm/pipelines/sales';
/** Saves the pipeline's rule with `change` applied, at its current version (what an admin's Save sends). */
async function saveRule(change: (rule: Record<string, unknown>) => Record<string, unknown>) {
  const current = (await (await request(PIPELINE)).json()) as {
    version: number;
    pricing: Record<string, unknown>;
  };
  const response = await request(
    PIPELINE,
    'PATCH',
    { pricing: change(current.pricing) },
    { ...key(), 'If-Match': `"${String(current.version)}"` },
  );
  expect(response.status).toBe(200);
}

describe('Deal value (CP2 T3)', { timeout: 20_000 }, () => {
  it('shows the pricing summary and groups the offered prices by product', async () => {
    await open(`/crm?peek=${companyKey('Kestrel Robotics')}`);
    const section = await sectionOfDrawer('Kestrel Robotics');
    expect(
      await section.findByText(/^Stripe prices: \d+ offered, quantity from Seats/),
    ).toBeVisible();
    const picker = await section.findByRole('combobox', { name: 'Stripe price' });
    expect(picker).toHaveValue('price_seat_month');
    const groups = Array.from(picker.querySelectorAll('optgroup')).map((g) => g.label);
    expect(groups).toEqual(['Acme seats', 'Acme plans', 'Services']);
    const seats = within(picker.querySelector('optgroup[label="Acme seats"]') as HTMLElement);
    expect(seats.getByRole('option', { name: 'Volume, monthly' })).toBeInTheDocument();
    expect(seats.queryByRole('option', { name: /\(2025\)/ })).toBeNull();
    // The nickname is shown, never the price id.
    expect(within(picker).queryByText(/price_/)).toBeNull();
  });

  it("shows the deal's value in the project's currency (CP3a)", async () => {
    setProjectCurrency('EUR');
    await open(`/crm?peek=${companyKey('Halcyon Pay')}`);
    const section = await sectionOfDrawer('Halcyon Pay');
    await waitFor(() => {
      expect(rowOf(section, 'Value')).toHaveTextContent('€5,666.67/mo');
    });
  });

  it("lists the deal's own price when it is archived in Stripe, with a notice", async () => {
    const deal = dealOf('Kestrel Robotics');
    const archived = catalogPriceById('price_seat_2025');
    if (!archived) throw new Error('fixture price missing');
    deal.price = snapshotOf(archived, mockPricing.rule);
    await open(`/crm?peek=${deal.company}`);
    const section = await sectionOfDrawer('Kestrel Robotics');
    const picker = await section.findByRole('combobox', { name: 'Stripe price' });
    expect(picker).toHaveValue('price_seat_2025');
    expect(
      within(picker).getByRole('option', {
        name: 'Per seat, monthly (2025) (archived in Stripe)',
      }),
    ).toBeInTheDocument();
    expect(await section.findByRole('status', { name: 'Archived in Stripe' })).toHaveTextContent(
      'The deal keeps this price.',
    );
  });

  it('picking a price patches price_id and shows the new Stripe bills line', async () => {
    const user = userEvent.setup();
    const deal = dealOf('Kestrel Robotics');
    await open(`/crm?peek=${deal.company}`);
    const section = await sectionOfDrawer('Kestrel Robotics');
    const picker = await section.findByRole('combobox', { name: 'Stripe price' });
    await waitFor(() => {
      expect(rowOf(section, 'Stripe bills')).toHaveTextContent('$80 × 60 = $4,800 per month');
    });
    await user.selectOptions(picker, 'Volume, monthly');
    await waitFor(() => {
      expect(writesTo(`/deals/${deal.key}`)).toHaveLength(1);
    });
    expect(writesTo(`/deals/${deal.key}`)[0]?.body).toMatchObject({
      price_id: 'price_seat_volume',
    });
    await waitFor(() => {
      expect(rowOf(section, 'Stripe bills')).toHaveTextContent('60 at $80 each = $4,800 per month');
    });
  });

  it('types a quantity over the counted field and goes back with "Use the field"', async () => {
    const user = userEvent.setup();
    const deal = dealOf('Kestrel Robotics');
    await open(`/crm?peek=${deal.company}`);
    const section = await sectionOfDrawer('Kestrel Robotics');
    const quantity = await section.findByRole('textbox', { name: 'Quantity' });
    await waitFor(() => {
      expect(quantity).toHaveValue('60');
    });
    expect(section.getByText('From Seats')).toBeVisible();
    expect(section.queryByRole('button', { name: 'Use the field' })).toBeNull();
    await user.clear(quantity);
    await user.type(quantity, '80{Enter}');
    await waitFor(() => {
      expect(writesTo(`/deals/${deal.key}`)).toHaveLength(1);
    });
    expect(writesTo(`/deals/${deal.key}`)[0]?.body).toMatchObject({ quantity: 80 });
    expect(await section.findByText('Typed on the deal')).toBeVisible();
    await waitFor(() => {
      expect(rowOf(section, 'Stripe bills')).toHaveTextContent('$80 × 80 = $6,400 per month');
    });
    await user.click(section.getByRole('button', { name: 'Use the field' }));
    await waitFor(() => {
      expect(writesTo(`/deals/${deal.key}`)).toHaveLength(2);
    });
    expect(writesTo(`/deals/${deal.key}`)[1]?.body).toMatchObject({ quantity: null });
    expect(await section.findByText('From Seats')).toBeVisible();
  });

  it('reads the Stripe bills line from the tiers, the quantity and the billed amount', async () => {
    // An annual per-unit price: 85 seats at $800 a year, shown with its monthly value.
    await open(`/crm?peek=${companyKey('Halcyon Pay')}`);
    const halcyon = await sectionOfDrawer('Halcyon Pay');
    await waitFor(() => {
      expect(rowOf(halcyon, 'Stripe bills')).toHaveTextContent(
        '$800 × 85 = $68,000 per year, $5,666.67/mo',
      );
    });
    expect(rowOf(halcyon, 'Value')).toHaveTextContent('$5,666.67/mo');
    expect(halcyon.getByText('From Stripe')).toBeVisible();
    cleanup();
    signIn(0);
    // A volume price: every unit at the tier the quantity falls in.
    await open(`/crm?peek=${companyKey('Brightline Health')}`);
    const brightline = await sectionOfDrawer('Brightline Health');
    await waitFor(() => {
      expect(rowOf(brightline, 'Stripe bills')).toHaveTextContent(
        '400 at $40 each = $16,000 per month',
      );
    });
  });

  it('shows "Overridden" with the computed value and resets to computed', async () => {
    const user = userEvent.setup();
    const deal = dealOf('Larkspur Bank');
    await open(`/crm?peek=${deal.company}`);
    const section = await sectionOfDrawer('Larkspur Bank');
    await waitFor(() => {
      expect(rowOf(section, 'Value')).toHaveTextContent('$20,000/mo');
    });
    expect(rowOf(section, 'Value')).toHaveTextContent('Overridden');
    expect(rowOf(section, 'Value')).toHaveTextContent('The price gives $29,500/mo');
    expect(rowOf(section, 'Stripe bills')).toHaveTextContent(
      'brackets added up = $29,500 per month',
    );
    await user.click(section.getByRole('button', { name: 'Reset to computed' }));
    await waitFor(() => {
      expect(writesTo(`/deals/${deal.key}`)).toHaveLength(1);
    });
    expect(writesTo(`/deals/${deal.key}`)[0]?.body).toMatchObject({ value_cents: null });
    await waitFor(() => {
      expect(rowOf(section, 'Value')).toHaveTextContent('$29,500/mo');
    });
    expect(section.queryByRole('button', { name: 'Reset to computed' })).toBeNull();
    expect(rowOf(section, 'Value')).toHaveTextContent('From Stripe');
  });

  it('types an override in dollars', async () => {
    const user = userEvent.setup();
    const deal = dealOf('Kestrel Robotics');
    await open(`/crm?peek=${deal.company}`);
    const section = await sectionOfDrawer('Kestrel Robotics');
    await user.type(
      await section.findByRole('textbox', { name: 'Override the value' }),
      '4000{Enter}',
    );
    await waitFor(() => {
      expect(writesTo(`/deals/${deal.key}`)).toHaveLength(1);
    });
    expect(writesTo(`/deals/${deal.key}`)[0]?.body).toMatchObject({ value_cents: 400_000 });
    await waitFor(() => {
      expect(rowOf(section, 'Value')).toHaveTextContent('Overridden');
    });
    expect(rowOf(section, 'Value')).toHaveTextContent('$4,000/mo');
  });

  it('shows a deal with no price as a manual value, with no legacy mark and no reset (CP3c)', async () => {
    await open(`/crm?peek=${companyKey('Tessellate AI')}`);
    const section = await sectionOfDrawer('Tessellate AI');
    const picker = await section.findByRole('combobox', { name: 'Stripe price' });
    expect(picker).toHaveValue('');
    expect(
      within(picker).getByRole('option', { name: 'No price (manual value)' }),
    ).toBeInTheDocument();
    await waitFor(() => {
      expect(rowOf(section, 'Value')).toHaveTextContent('$2,400/mo');
    });
    const value = rowOf(section, 'Value');
    expect(within(value).getByText('Manual value')).toBeVisible();
    expect(value).not.toHaveTextContent('Legacy rule');
    expect(value).not.toHaveTextContent('Overridden');
    expect(section.queryByText('Legacy rule')).toBeNull();
    expect(section.queryByRole('button', { name: 'Reset to computed' })).toBeNull();
    // The field is the manual pipeline's: "Set value", with no override wording.
    expect(section.getByText('Set value', { selector: 'span' })).toBeVisible();
    expect(section.queryByText('Override', { selector: 'span' })).toBeNull();
    const input = section.getByRole('textbox', { name: 'Deal value' });
    expect(input).toHaveAttribute('placeholder', 'Value');
    expect(section.queryByRole('textbox', { name: 'Override the value' })).toBeNull();
    // The known quantity still shows: it does not depend on a price.
    expect(section.getByRole('textbox', { name: 'Quantity' })).toHaveValue('30');
    expect(section.queryByText('Stripe bills')).toBeNull();
  });

  it('types a value on a deal with no price: no override, no reset, no "price gives" (CP3c)', async () => {
    const user = userEvent.setup();
    const deal = dealOf('Tessellate AI');
    await open(`/crm?peek=${deal.company}`);
    const section = await sectionOfDrawer('Tessellate AI');
    await user.type(await section.findByRole('textbox', { name: 'Deal value' }), '4000{Enter}');
    await waitFor(() => {
      expect(rowOf(section, 'Value')).toHaveTextContent('$4,000/mo');
    });
    expect(writesTo(`/deals/${deal.key}`)).toHaveLength(1);
    expect(writesTo(`/deals/${deal.key}`)[0]?.body).toMatchObject({ value_cents: 400_000 });
    const value = rowOf(section, 'Value');
    expect(within(value).getByText('Manual value')).toBeVisible();
    expect(value).not.toHaveTextContent('Overridden');
    expect(value).not.toHaveTextContent('The price gives');
    expect(section.queryByRole('button', { name: 'Reset to computed' })).toBeNull();
  });

  it('clearing the value of a deal with no price sends nothing: there is nothing to reset to (CP3c)', async () => {
    const user = userEvent.setup();
    const deal = dealOf('Tessellate AI');
    await open(`/crm?peek=${deal.company}`);
    const section = await sectionOfDrawer('Tessellate AI');
    const input = await section.findByRole('textbox', { name: 'Deal value' });
    await user.type(input, '5');
    await user.clear(input);
    await user.tab();
    expect(writesTo(`/deals/${deal.key}`)).toHaveLength(0);
    expect(rowOf(section, 'Value')).toHaveTextContent('$2,400/mo');
  });

  it('does not reset an override just because its empty field was tabbed through', async () => {
    const user = userEvent.setup();
    const deal = dealOf('Larkspur Bank');
    await open(`/crm?peek=${deal.company}`);
    const section = await sectionOfDrawer('Larkspur Bank');
    const input = await section.findByRole('textbox', { name: 'Override the value' });
    await user.click(input);
    await user.tab();
    expect(writesTo(`/deals/${deal.key}`)).toHaveLength(0);
  });

  it('shows the win probability and the weighted value of an open deal', async () => {
    await open(`/crm?peek=${companyKey('Halcyon Pay')}`);
    const section = await sectionOfDrawer('Halcyon Pay');
    await waitFor(() => {
      expect(rowOf(section, 'Win probability')).toHaveTextContent(
        '55% at Demo · $3,116.67/mo weighted',
      );
    });
  });

  it('shows the typed value only on a Manual pipeline', async () => {
    await saveRule((rule) => ({ ...rule, mode: 'manual', offer: [] }));
    const deal = dealOf('Kestrel Robotics');
    await open(`/crm?peek=${deal.company}`);
    const section = await sectionOfDrawer('Kestrel Robotics');
    expect(await section.findByText('Typed on each deal')).toBeVisible();
    expect(section.queryByRole('combobox', { name: 'Stripe price' })).toBeNull();
    expect(section.queryByRole('textbox', { name: 'Quantity' })).toBeNull();
    expect(section.queryByText('Stripe bills')).toBeNull();
    await waitFor(() => {
      expect(rowOf(section, 'Value')).toHaveTextContent('$4,800/mo');
    });
    expect(section.queryByText('Overridden')).toBeNull();
    const user = userEvent.setup();
    await user.type(section.getByRole('textbox', { name: 'Deal value' }), '5000{Enter}');
    await waitFor(() => {
      expect(writesTo(`/deals/${deal.key}`)).toHaveLength(1);
    });
    expect(writesTo(`/deals/${deal.key}`)[0]?.body).toMatchObject({ value_cents: 500_000 });
  });

  it('shows a refused price inline and keeps the deal as it was', async () => {
    const user = userEvent.setup();
    server.use(
      http.patch('/api/v1/deals/:key', () =>
        problem(422, 'crm.price_not_offered', 'This price is not offered', {
          errors: [
            {
              pointer: '/price_id',
              code: 'not_offered',
              message: 'The pipeline does not offer this price any more.',
            },
          ],
        }),
      ),
    );
    await open(`/crm?peek=${companyKey('Kestrel Robotics')}`);
    const section = await sectionOfDrawer('Kestrel Robotics');
    const picker = await section.findByRole('combobox', { name: 'Stripe price' });
    await user.selectOptions(picker, 'Volume, monthly');
    expect(await section.findByRole('alert')).toHaveTextContent(
      'The pipeline does not offer this price any more.',
    );
    await waitFor(() => {
      expect(picker).toHaveValue('price_seat_month');
    });
  });

  it('keeps a closed deal read-only: its value and price, no pickers', async () => {
    await open(`/crm?peek=${companyKey('Fernhill Studio')}`);
    const section = await sectionOfDrawer('Fernhill Studio');
    await waitFor(() => {
      expect(rowOf(section, 'Value')).toHaveTextContent(/\$2,400\/mo/);
    });
    expect(section.queryByRole('combobox', { name: 'Stripe price' })).toBeNull();
    expect(section.queryByRole('textbox', { name: 'Override the value' })).toBeNull();
    expect(section.queryByText('Win probability')).toBeNull();
  });

  it('shows the same section, with the same behaviour, on the full company page (M3)', async () => {
    const user = userEvent.setup();
    const deal = dealOf('Halcyon Pay');
    await open(`/crm/companies/${deal.company}`);
    const section = await sectionOfPage();
    await waitFor(() => {
      expect(rowOf(section, 'Stripe bills')).toHaveTextContent(
        '$800 × 85 = $68,000 per year, $5,666.67/mo',
      );
    });
    const picker = section.getByRole('combobox', { name: 'Stripe price' });
    await user.selectOptions(picker, 'Per seat, monthly');
    await waitFor(() => {
      expect(writesTo(`/deals/${deal.key}`)).toHaveLength(1);
    });
    expect(writesTo(`/deals/${deal.key}`)[0]?.body).toMatchObject({ price_id: 'price_seat_month' });
    await waitFor(() => {
      expect(rowOf(section, 'Value')).toHaveTextContent('$6,800/mo');
    });
    // The Profile no longer carries a calculated quote: the count only, no price.
    const profile = within(screen.getByRole('region', { name: 'Profile' }));
    expect(profile.getByText('Seats').nextElementSibling).toHaveTextContent(/^85/);
    expect(profile.queryByText(/per seat/)).toBeNull();
  });

  it('puts the section before the Profile in the drawer and drops the old quote from it (M3)', async () => {
    await open(`/crm?peek=${companyKey('Kestrel Robotics')}`);
    const drawer = within(await drawerOf('Kestrel Robotics'));
    const value = await drawer.findByRole('region', { name: 'Deal value' });
    const profile = await drawer.findByRole('region', { name: 'Profile' });
    expect(value.compareDocumentPosition(profile) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(within(profile).queryByText(/per seat/)).toBeNull();
    expect(within(profile).queryByText(/\/mo/)).toBeNull();
  });

  it('keeps a one-time $2,500 deal one-time through Manual and back to Stripe (M4)', async () => {
    const user = userEvent.setup();
    const deal = dealOf('Mosaic Retail');
    const url = `/crm?peek=${deal.company}`;
    const noMonthly = (row: HTMLElement) => {
      expect(row).toHaveTextContent('$2,500 one-time');
      expect(row.textContent).not.toMatch(/\/mo/);
    };

    // Stripe: the onboarding price, once.
    const view = await open(url);
    let section = await sectionOfDrawer('Mosaic Retail');
    await waitFor(() => {
      noMonthly(rowOf(section, 'Value'));
    });
    expect(rowOf(section, 'Stripe bills')).toHaveTextContent('$2,500 once');
    expect(section.queryByRole('textbox', { name: 'Quantity' })).toBeNull();
    expect(section.getByText('From Stripe')).toBeVisible();

    // Manual: the amount freezes as a typed one-time amount.
    const stripeRule = (
      (await (await request(PIPELINE)).json()) as { pricing: Record<string, unknown> }
    ).pricing;
    await saveRule((rule) => ({ ...rule, mode: 'manual', offer: [] }));
    view.unmount();
    signIn(0);
    await open(url);
    section = await sectionOfDrawer('Mosaic Retail');
    await waitFor(() => {
      noMonthly(rowOf(section, 'Value'));
    });
    expect(section.queryByText('Stripe bills')).toBeNull();
    expect(section.getByRole('textbox', { name: 'Deal value' })).toBeVisible();

    // Back to Stripe: the typed amount stays one-time, as an override of the price's one-time value.
    await saveRule(() => stripeRule);
    cleanup();
    signIn(0);
    await open(url);
    section = await sectionOfDrawer('Mosaic Retail');
    await waitFor(() => {
      expect(rowOf(section, 'Value')).toHaveTextContent('Overridden');
    });
    noMonthly(rowOf(section, 'Value'));
    expect(rowOf(section, 'Value')).toHaveTextContent('The price gives $2,500');

    // Edit and reset: still one-time, never in the monthly figures.
    await user.type(section.getByRole('textbox', { name: 'Override the value' }), '3000{Enter}');
    await waitFor(() => {
      expect(rowOf(section, 'Value')).toHaveTextContent('$3,000 one-time');
    });
    expect(rowOf(section, 'Value').textContent).not.toMatch(/\/mo/);
    await user.click(section.getByRole('button', { name: 'Reset to computed' }));
    await waitFor(() => {
      expect(rowOf(section, 'Value')).toHaveTextContent('From Stripe');
    });
    noMonthly(rowOf(section, 'Value'));
    // A one-time deal has no monthly weighted value.
    expect(rowOf(section, 'Win probability').textContent).not.toMatch(/weighted/);
  });
});
