import type { Workspace, WorkspaceColumn } from '../types';

/** `$4,500` from minor units; whole units, as the mockup's money. */
export function moneyText(cents: number, currency: string): string {
  try {
    return new Intl.NumberFormat('en-US', {
      style: 'currency',
      currency: currency.toUpperCase(),
      maximumFractionDigits: 0,
    }).format(cents / 100);
  } catch {
    return `${String(Math.round(cents / 100))} ${currency.toUpperCase()}`;
  }
}

/** The account metric of a column, `–` when the row has none. */
export function metricOf(row: Workspace, column: WorkspaceColumn): string {
  const found = row.metrics.find((m) => m.key === column.key);
  return found ? found.value.toLocaleString('en-US', { maximumFractionDigits: 1 }) : '–';
}

/** `northwind`'s key in the URL: `<namespace>/<account>`. */
export const accountParam = (w: Pick<Workspace, 'namespace' | 'account_id'>): string =>
  `${w.namespace}/${w.account_id}`;

export function parseAccount(
  value: string | undefined,
): { namespace: string; accountId: string } | undefined {
  if (!value) return undefined;
  const at = value.indexOf('/');
  if (at < 1 || at === value.length - 1) return undefined;
  return { namespace: value.slice(0, at), accountId: value.slice(at + 1) };
}
