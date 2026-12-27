import { moduleCodeOf } from './api';
import { ERROR_MESSAGE, formatMoney } from './model';
import type { BurnRow, Money, SpendSummary, SpendValue } from './types';

/*
 * One company currency (CMP-FR-48, ADR-0107 amendment): every figure on a Campaigns screen is a
 * single amount in the company currency, or a dash. These helpers read a spend value of either
 * API shape (CM7a's single `Money`, or the older per-currency list) and never sum, convert or
 * split by currency. "No spend" is a dash, never a zero.
 */

/** The server's code for money in a currency other than the company's (422). */
export const CURRENCY_MISMATCH = 'campaigns.currency_mismatch';

/** The one amount of a spend value: the single `Money`, or the only entry of the older list. */
export function singleMoney(value: SpendValue | undefined): Money | undefined {
  if (value === null || value === undefined) return undefined;
  return Array.isArray(value) ? value[0] : value;
}

/** The amount with its own currency, or a dash when there is none. */
export function moneyOrDash(value: SpendValue | undefined): string {
  const money = singleMoney(value);
  return money === undefined ? '–' : formatMoney(money);
}

/** Whether a failed write was refused for money in another currency than the company's. */
export const isCurrencyMismatch = (error: unknown): boolean =>
  moduleCodeOf(error) === CURRENCY_MISMATCH;

/** The total of a spend read: CM7a's `total`, else the older `totals` list. */
export function spendTotalOf(summary: {
  total?: Money | null | undefined;
  totals?: Money[] | undefined;
}): Money | undefined {
  if (summary.total !== undefined) return singleMoney(summary.total);
  return singleMoney(summary.totals);
}

/** The burn rows of a spend read: none, the one row, or the older row per currency. */
export function burnRowsOf(summary: Pick<SpendSummary, 'burn'>): BurnRow[] {
  const { burn } = summary;
  if (burn === null || burn === undefined) return [];
  return Array.isArray(burn) ? burn : [burn];
}

/**
 * Spend divided by results, in the spend's own currency and rounded to minor units, whenever
 * both exist and the results are above zero. Otherwise a dash (never zero).
 */
export function costPerResultText(spend: SpendValue | undefined, results: number | null): string {
  const money = singleMoney(spend);
  if (money === undefined || results === null || results <= 0) return '–';
  return formatMoney({
    amount_minor: Math.round(money.amount_minor / results),
    currency: money.currency,
  });
}

/** The inline words of a `currency_mismatch`, naming the currency when it is known. */
export const currencyMismatchText = (currency: string | undefined): string =>
  currency === undefined
    ? (ERROR_MESSAGE[CURRENCY_MISMATCH] ?? '')
    : `This amount is not in the company currency. Use ${currency}, the unit next to the field.`;
