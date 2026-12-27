import { describe, expect, it } from 'vitest';
import {
  billsLine,
  dayDiff,
  fmtDay,
  fmtN,
  money,
  moneyIn,
  perMonth,
  pipelineHeader,
} from './format';
import { filterText } from './search-params';

describe('format (mockup vCrm)', () => {
  it('writes money as the mockup does', () => {
    expect(money(3600)).toBe('$3,600');
    expect(money(21_600)).toBe('$21.6k');
    expect(money(30_000)).toBe('$30k');
  });

  it('writes the header from the open totals, without the one-time part at zero', () => {
    const totals = { open: 7, totalCents: 2_160_000, weightedCents: 940_000, oneTimeCents: 0 };
    expect(pipelineHeader(totals)).toBe('7 open deals · $21.6k/mo · $9,400/mo weighted');
    expect(pipelineHeader({ ...totals, open: 1, oneTimeCents: 250_000 })).toBe(
      '1 open deal · $21.6k/mo · $9,400/mo weighted · $2,500 one-time',
    );
    expect(pipelineHeader(totals, 'EUR')).toBe('7 open deals · €21.6k/mo · €9,400/mo weighted');
  });
});

describe('filterText', () => {
  it('joins the owner and the text into the DSL', () => {
    expect(filterText({})).toBeUndefined();
    expect(filterText({ owner: '0192f3a0-0000-7000-8000-000000000001' })).toBe(
      'owner:0192f3a0-0000-7000-8000-000000000001',
    );
    expect(filterText({ owner: '@me', q: ' stage:demo ' })).toBe('owner:@me stage:demo');
    expect(filterText({ q: '  ' })).toBeUndefined();
  });
});

describe('dates and numbers (mockup app.js)', () => {
  const today = '2026-10-20';
  it('writes days as the mockup does', () => {
    expect(fmtDay('2026-10-20', today)).toBe('Today');
    expect(fmtDay('2026-10-19', today)).toBe('Yesterday');
    expect(fmtDay('2026-10-21', today)).toBe('Tomorrow');
    expect(fmtDay('2026-10-23', today)).toBe('Fri, Oct 23');
    expect(fmtDay('2026-10-12', today)).toBe('Oct 12');
    expect(fmtDay('2026-10-17T09:30:00Z', today)).toBe('Sat, Oct 17');
  });
  it('counts overdue days and groups numbers', () => {
    expect(dayDiff('2026-10-18', today)).toBe(-2);
    expect(fmtN(220)).toBe('220');
    expect(fmtN(1200)).toBe('1,200');
  });
});

describe('pricing money (CP2)', () => {
  it('writes money in the currency of the pipeline or the price', () => {
    expect(moneyIn(425_000)).toBe('$4,250');
    expect(moneyIn(425_050)).toBe('$4,250.50');
    expect(moneyIn(2_160_000, 'USD', true)).toBe('$21.6k');
    expect(moneyIn(2_000_000, 'USD', true)).toBe('$20k');
    expect(moneyIn(5500, 'EUR')).toBe('€55');
    expect(moneyIn(4800, 'GBP')).toBe('£48');
    expect(moneyIn(1200, 'CHF')).toBe('CHF 12');
    // Real catalog codes are lower case.
    expect(moneyIn(8000, 'usd')).toBe('$80');
    expect(moneyIn(5500, 'eur')).toBe('€55');
    expect(moneyIn(1200, 'chf')).toBe('CHF 12');
    expect(perMonth(360_000)).toBe('$3,600/mo');
    expect(perMonth(2_160_000, 'USD', true)).toBe('$21.6k/mo');
  });
});

describe('the "Stripe bills" line (ADR-0111)', () => {
  const base = { currency: 'USD', interval: 'month', interval_count: 1 };
  it('writes unit times quantity with the yearly figure and the monthly value', () => {
    const annual = {
      ...base,
      price_type: 'recurring',
      billing_scheme: 'per_unit',
      interval: 'year',
      unit_amount_decimal: '60000',
    };
    expect(billsLine(annual, { quantity: 85, billedCents: 5_100_000, monthlyCents: 425_000 })).toBe(
      '$600 × 85 = $51,000 per year, $4,250/mo',
    );
  });

  it('names a tier flat amount in the explanation', () => {
    const tiers = [
      { up_to: 10, unit_amount_decimal: '100', flat_amount_decimal: '2000' },
      { up_to: null, unit_amount_decimal: '50', flat_amount_decimal: null },
    ];
    const volume = {
      ...base,
      price_type: 'recurring',
      billing_scheme: 'tiered',
      tiers_mode: 'volume',
      tiers,
    };
    expect(billsLine(volume, { quantity: 5, billedCents: 2500 })).toBe(
      '5 at $1 each + $20 flat = $25 per month',
    );
    // A tier with no flat amount reads as before.
    expect(billsLine(volume, { quantity: 20, billedCents: 1000 })).toBe(
      '20 at $0.50 each = $10 per month',
    );
    const graduated = { ...volume, tiers_mode: 'graduated' };
    expect(billsLine(graduated, { quantity: 5, billedCents: 2500 })).toBe(
      'brackets and flat amounts added up = $25 per month',
    );
    expect(billsLine(graduated, { quantity: 20, billedCents: 3000 })).toBe(
      'brackets and flat amounts added up = $30 per month',
    );
  });

  it('omits the monthly figure for a monthly price and the multiplication for one unit', () => {
    const monthly = {
      ...base,
      price_type: 'recurring',
      billing_scheme: 'per_unit',
      unit_amount_decimal: '8000',
    };
    expect(billsLine(monthly, { quantity: 60, billedCents: 360_000, monthlyCents: 360_000 })).toBe(
      '$80 × 60 = $3,600 per month',
    );
    const plan = { ...monthly, unit_amount_decimal: '149900', quantity_one: true };
    expect(billsLine(plan, { quantity: 1, billedCents: 149_900, monthlyCents: 149_900 })).toBe(
      '$1,499 per month',
    );
    expect(billsLine(monthly, { quantity: 1, billedCents: 149_900, quantityOne: true })).toBe(
      '$1,499 per month',
    );
  });

  it('writes volume tiers by the bracket the server billed and graduated tiers as brackets', () => {
    const tiers = [
      { up_to: 99, unit_amount_decimal: '8000' },
      { up_to: 249, unit_amount_decimal: '5000' },
      { up_to: null, unit_amount_decimal: '4000' },
    ];
    const volume = {
      ...base,
      price_type: 'recurring',
      billing_scheme: 'tiered',
      tiers_mode: 'volume',
      tiers,
    };
    expect(billsLine(volume, { quantity: 400, billedCents: 1_600_000 })).toBe(
      '400 at $40 each = $16,000 per month',
    );
    expect(billsLine(volume, { quantity: 99, billedCents: 594_000 })).toBe(
      '99 at $80 each = $5,940 per month',
    );
    expect(
      billsLine({ ...volume, tiers_mode: 'graduated' }, { quantity: 400, billedCents: 1_850_000 }),
    ).toBe('brackets added up = $18,500 per month');
  });

  it('writes a transform_quantity pack, a quarterly price and a one-time price', () => {
    const pack = {
      ...base,
      price_type: 'recurring',
      billing_scheme: 'per_unit',
      unit_amount_decimal: '50000',
      transform_quantity: { divide_by: 10, round: 'up' },
    };
    expect(billsLine(pack, { quantity: 85, billedCents: 450_000 })).toBe(
      '85 in packs of 10, rounded up, at $500 a pack = $4,500 per month',
    );
    const quarterly = {
      ...base,
      price_type: 'recurring',
      billing_scheme: 'per_unit',
      interval_count: 3,
      unit_amount_decimal: '3000',
    };
    expect(billsLine(quarterly, { quantity: 10, billedCents: 30_000, monthlyCents: 10_000 })).toBe(
      '$30 × 10 = $300 per 3 months, $100/mo',
    );
    const once = {
      currency: 'USD',
      price_type: 'one_time',
      billing_scheme: 'per_unit',
      unit_amount_decimal: '250000',
      quantity_one: true,
    };
    expect(billsLine(once, { quantity: 1, billedCents: 250_000 })).toBe('$2,500 once');
  });

  it('writes nothing without a billed amount or a quantity', () => {
    const price = {
      ...base,
      price_type: 'recurring',
      billing_scheme: 'per_unit',
      unit_amount_decimal: '8000',
    };
    expect(billsLine(price, { quantity: 4, billedCents: null })).toBeNull();
    expect(billsLine(price, { quantity: null, billedCents: 100 })).toBeNull();
  });
});
