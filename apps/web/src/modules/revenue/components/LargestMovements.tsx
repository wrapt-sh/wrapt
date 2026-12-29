import { cn } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { EntityLink, useContact, usePluginEnabled } from '@/shell/sdk';
import { billingLabel, dayLabel, moneyFull, moneySigned, monthLong } from '../format';
import type { MovementList, MovementRow, RevenueCustomerRef } from '../types';
import { Panel, R, Table, TD, TH } from './Panel';
import { deltaTone, MovementType } from './parts';

/** "$6,500 → $7,500 MRR", then the server's note ("Payment stopped", "MRR override"). */
export function movementDetail(row: MovementRow): string {
  const arrow = `${moneyFull(row.mrr_before_cents, row.currency ?? 'usd')} → ${moneyFull(row.mrr_after_cents, row.currency ?? 'usd')} MRR`;
  return row.detail ? `${arrow} · ${row.detail}` : arrow;
}

/** The Linked column: the CRM company by name, or "Unmapped → map" to the mapping settings. */
export function Linked({ row }: { row: MovementRow }) {
  return <CompanyLink customer={row.customer} />;
}

/** A customer's CRM company by name, or "Unmapped → map" to the mapping settings. */
export function CompanyLink({ customer }: { customer: RevenueCustomerRef }) {
  const company = customer.company;
  // Without the CRM the name opens the company's panel, or is plain text, and mapping waits.
  const crm = usePluginEnabled('crm');
  const { opens } = useContact(company?.key);
  if (company) {
    if (!opens) return <span className="text-fg-3">{company.name}</span>;
    return (
      <EntityLink
        refId={company.key}
        className="inline-flex h-5.5 max-w-full items-center rounded-md border border-line-2 bg-surface px-1.75 text-sm leading-none whitespace-nowrap text-fg hover:bg-hover"
      >
        {company.name}
      </EntityLink>
    );
  }
  if (!crm) return <span className="text-fg-3">–</span>;
  return (
    <Link
      to="/revenue/settings/$section"
      params={{ section: 'mapping' }}
      search={{ source: customer.source }}
      className="text-accent-ink hover:underline"
    >
      Unmapped → map
    </Link>
  );
}

/**
 * "Largest movements in October" (mockup): date, customer, movement, MRR change, detail, billing
 * and the CRM link. Clicking a row opens that customer's activities (the drill-down).
 */
export function LargestMovements({
  list,
  selected,
  onSelect,
}: {
  list: MovementList;
  selected: MovementRow | null;
  onSelect: (row: MovementRow) => void;
}) {
  return (
    <Panel
      title={`Largest movements in ${monthLong(list.to)}`}
      note={`${String(list.items.length)} of ${String(list.total)} · linked to the CRM`}
    >
      {list.items.length === 0 ? (
        <p className="text-fg-3">No movements in this period.</p>
      ) : (
        <Table>
          <thead>
            <tr>
              <th className={TH}>Date</th>
              <th className={TH}>Customer</th>
              <th className={TH}>Movement</th>
              <th className={cn(TH, R)}>MRR change</th>
              <th className={TH}>Detail</th>
              <th className={TH}>Billing</th>
              <th className={TH}>Linked</th>
            </tr>
          </thead>
          <tbody>
            {list.items.map((row) => {
              const key = `${row.subscription_id}-${row.at}-${row.kind}`;
              const on =
                selected !== null &&
                selected.customer.customer_id === row.customer.customer_id &&
                selected.customer.source === row.customer.source;
              return (
                <tr
                  key={key}
                  className={cn('group/row cursor-pointer hover:bg-hover', on && 'bg-hover')}
                  onClick={() => {
                    onSelect(row);
                  }}
                >
                  <td className={cn(TD, 'text-fg-2')}>{dayLabel(row.at)}</td>
                  <td className={TD}>
                    <button
                      type="button"
                      aria-label={`Activities of ${row.customer.name}`}
                      aria-pressed={on}
                      className="cursor-pointer text-left text-fg hover:underline"
                    >
                      {row.customer.name}
                    </button>
                  </td>
                  <td className={TD}>
                    <MovementType kind={row.kind} />
                  </td>
                  <td className={cn(TD, R, deltaTone(row.mrr_delta_cents))}>
                    {moneySigned(row.mrr_delta_cents, row.currency ?? 'usd')}
                  </td>
                  <td className={cn(TD, 'text-fg-2')}>{movementDetail(row)}</td>
                  <td className={cn(TD, 'text-fg-2')}>{billingLabel(row.billing_interval)}</td>
                  <td
                    className={TD}
                    onClick={(event) => {
                      event.stopPropagation();
                    }}
                  >
                    <Linked row={row} />
                  </td>
                </tr>
              );
            })}
          </tbody>
        </Table>
      )}
    </Panel>
  );
}
