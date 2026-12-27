import { ApiError } from '@wrapt/api-client/query';
import { describe, expect, it } from 'vitest';
import {
  burnRowsOf,
  costPerResultText,
  currencyMismatchText,
  isCurrencyMismatch,
  moneyOrDash,
  singleMoney,
  spendTotalOf,
} from './currency-model';
import type { Money, SpendSummary } from './types';

const usd = (amount_minor: number): Money => ({ amount_minor, currency: 'USD' });
const eur = (amount_minor: number): Money => ({ amount_minor, currency: 'EUR' });

describe('singleMoney', () => {
  it('passes a single value through and reads nothing as undefined', () => {
    expect(singleMoney(eur(8000))).toEqual(eur(8000));
    expect(singleMoney(null)).toBeUndefined();
    expect(singleMoney(undefined)).toBeUndefined();
  });

  it('reads the older list as its one entry, never a sum', () => {
    expect(singleMoney([])).toBeUndefined();
    expect(singleMoney([eur(8000)])).toEqual(eur(8000));
    expect(singleMoney([eur(8000), eur(500)])).toEqual(eur(8000));
  });
});

describe('moneyOrDash', () => {
  it('shows the amount with its own currency, and no spend as a dash, never a zero', () => {
    expect(moneyOrDash(usd(42000))).toBe('$420');
    expect(moneyOrDash(eur(8000))).toBe('€80');
    expect(moneyOrDash([eur(8000)])).toBe('€80');
    expect(moneyOrDash(null)).toBe('–');
    expect(moneyOrDash([])).toBe('–');
    expect(moneyOrDash(undefined)).toBe('–');
  });
});

describe('isCurrencyMismatch', () => {
  const problem = (moduleCode: string) =>
    new ApiError({
      kind: 'validation',
      status: 422,
      problem: { type: 'x', title: 'Unprocessable', status: 422, module_code: moduleCode },
    } as unknown as ConstructorParameters<typeof ApiError>[0]);

  it('is true for the 422 currency_mismatch module code only', () => {
    expect(isCurrencyMismatch(problem('campaigns.currency_mismatch'))).toBe(true);
    expect(isCurrencyMismatch(problem('campaigns.closed'))).toBe(false);
    expect(isCurrencyMismatch(new Error('boom'))).toBe(false);
    expect(isCurrencyMismatch(undefined)).toBe(false);
  });
});

describe('the spend read in either shape', () => {
  const base = { items: [] } as unknown as SpendSummary;

  it('takes the single total, else the older totals', () => {
    expect(spendTotalOf({ ...base, total: eur(5000) })).toEqual(eur(5000));
    expect(spendTotalOf({ ...base, total: null, totals: [usd(1)] })).toBeUndefined();
    expect(spendTotalOf({ ...base, totals: [eur(7000)] })).toEqual(eur(7000));
    expect(spendTotalOf(base)).toBeUndefined();
  });

  it('lists the burn as rows, from one row, a list or nothing', () => {
    const row = { currency: 'EUR', spent_minor: 5000, planned_minor: 10000 };
    expect(burnRowsOf({ ...base, burn: row })).toEqual([row]);
    expect(burnRowsOf({ ...base, burn: [row] })).toEqual([row]);
    expect(burnRowsOf({ ...base, burn: null })).toEqual([]);
    expect(burnRowsOf(base)).toEqual([]);
  });
});

describe('costPerResultText', () => {
  it('shows the cost whenever spend and results exist, in the spend currency', () => {
    expect(costPerResultText(eur(10000), 40)).toBe('€2.50');
    expect(costPerResultText([eur(10000)], 40)).toBe('€2.50');
  });

  it('shows a dash without spend or without results, never zero', () => {
    expect(costPerResultText(null, 40)).toBe('–');
    expect(costPerResultText(eur(10000), 0)).toBe('–');
    expect(costPerResultText(eur(10000), null)).toBe('–');
  });
});

describe('currencyMismatchText', () => {
  it('names the company currency when known, and has a general line when not', () => {
    expect(currencyMismatchText('EUR')).toContain('EUR');
    expect(currencyMismatchText(undefined)).toContain('company currency');
  });
});
