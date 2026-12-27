import { cn } from '@wrapt/ui';
import { billingLabel, dayLabel, moneySigned } from '../format';
import type { MovementRow } from '../types';
import { Linked, movementDetail } from './LargestMovements';
import { R, Table, TD, TH } from './Panel';
import { deltaTone, MovementType } from './parts';

/** A plain list of movements (the churned and reactivated lists): the Largest movements' columns. */
export function MovementRows({ rows }: { rows: readonly MovementRow[] }) {
  return (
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
        {rows.map((row) => (
          <tr key={`${row.subscription_id}-${row.at}-${row.kind}`} className="group/row">
            <td className={cn(TD, 'text-fg-2')}>{dayLabel(row.at)}</td>
            <td className={TD}>{row.customer.name}</td>
            <td className={TD}>
              <MovementType kind={row.kind} />
            </td>
            <td className={cn(TD, R, deltaTone(row.mrr_delta_cents))}>
              {moneySigned(row.mrr_delta_cents, row.currency ?? 'usd')}
            </td>
            <td className={cn(TD, 'text-fg-2')}>{movementDetail(row)}</td>
            <td className={cn(TD, 'text-fg-2')}>{billingLabel(row.billing_interval)}</td>
            <td className={TD}>
              <Linked row={row} />
            </td>
          </tr>
        ))}
      </tbody>
    </Table>
  );
}
