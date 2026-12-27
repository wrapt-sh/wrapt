import { EntityChip, Panel } from '@/shell/sdk';
import { formatDay, formatMoney } from '../model';
import type { OtherCurrencyRows } from '../types';
import { TablePanel, TD, TH } from './ListParts';

/** At most this many campaigns and spend rows are listed (the contract's cap). */
export const MISMATCH_LIMIT = 200;

interface Row {
  id: string;
  key: string;
  name: string | undefined;
  what: string;
  amount: string;
  currency: string;
  date: string;
}

/** The campaigns' planned budgets, then the spend rows, each with its own amount and currency. */
function rowsOf(rows: OtherCurrencyRows): Row[] {
  const names = new Map(rows.campaigns.map((c) => [c.key, c.name] as const));
  return [
    ...rows.campaigns.map((c) => ({
      id: `budget-${c.key}`,
      key: c.key,
      name: c.name,
      what: 'Planned budget',
      amount: formatMoney(c.budget),
      currency: c.budget.currency,
      date: '–',
    })),
    ...rows.spend.map((s) => ({
      id: `spend-${s.spend_id}`,
      key: s.campaign_key,
      name: names.get(s.campaign_key),
      what: 'Spend',
      amount: formatMoney(s.amount),
      currency: s.amount.currency,
      date: formatDay(s.date),
    })),
  ];
}

/**
 * Admin > Campaigns: the rows saved in another currency than the company's (mockup "Rows in
 * another currency"). They are left out of every total and refused when entered; nothing is
 * converted. Each links to its campaign by key and name. The list is cut at 200 campaigns and
 * 200 spend rows, and says so. `null` is what a non-admin gets from the server: nothing is shown.
 */
export function CurrencyMismatchList({
  rows,
  title = 'Rows in another currency',
  note = 'excluded from totals',
}: {
  rows: OtherCurrencyRows | null;
  /** The panel's name; the admin screen reuses the list for the rows a change would hit. */
  title?: string;
  /** What the count means, after the number. */
  note?: string;
}) {
  if (rows === null) return null;
  const list = rowsOf(rows);
  return (
    <Panel title={title} note={`${String(list.length)}${rows.truncated ? '+' : ''} ${note}`}>
      <div className="flex flex-col gap-2.5">
        {rows.truncated ? (
          <p role="note" className="text-[12.5px] text-fg-2">
            Showing the first {MISMATCH_LIMIT} campaigns and {MISMATCH_LIMIT} spend rows only. More
            rows are in another currency; correct these and reload to see the rest.
          </p>
        ) : null}
        <TablePanel>
          <table className="w-full border-collapse text-[12.5px]">
            <thead>
              <tr>
                <th className={TH}>Campaign</th>
                <th className={TH}>Row</th>
                <th className={`${TH} text-right`}>Amount</th>
                <th className={TH}>Currency</th>
                <th className={TH}>Date</th>
              </tr>
            </thead>
            <tbody>
              {list.length === 0 ? (
                <tr>
                  <td colSpan={5} className="px-2.5 py-3 text-center text-fg-3">
                    No rows in another currency.
                  </td>
                </tr>
              ) : (
                list.map((row) => (
                  <tr key={row.id} className="group/row">
                    <td className={TD}>
                      <EntityChip refId={row.key} title={row.name} />
                    </td>
                    <td className={TD}>{row.what}</td>
                    <td className={`${TD} text-right font-mono`}>{row.amount}</td>
                    <td className={TD}>
                      <span className="rounded-sm border border-line px-1.5 py-px font-mono text-[11px] text-fg-2">
                        {row.currency}
                      </span>
                    </td>
                    <td className={`${TD} text-fg-3`}>{row.date}</td>
                  </tr>
                ))
              )}
            </tbody>
          </table>
        </TablePanel>
      </div>
    </Panel>
  );
}
