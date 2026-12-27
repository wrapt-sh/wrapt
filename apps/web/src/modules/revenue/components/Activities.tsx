import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { cn } from '@wrapt/ui';
import { activitiesQuery } from '../api';
import { dayLabel, moneyFull, moneySigned } from '../format';
import type { MovementRow } from '../types';
import { Panel, R, Table, TD, TH } from './Panel';
import { deltaTone, LoadError, Loading, MovementType } from './parts';

/**
 * The activities drill-down (REV-FR-12): every underlying movement of one customer, newest first,
 * with the MRR before and after. Opens under the largest movements and closes with the button.
 */
export function Activities({
  row,
  segment,
  onClose,
}: {
  row: MovementRow;
  segment?: string | undefined;
  onClose: () => void;
}) {
  const { name, source, customer_id: id } = row.customer;
  const activities = useQuery(activitiesQuery(source, id, segment));
  const items = activities.data?.items;
  return (
    <Panel
      title={`Activities: ${name}`}
      {...(items ? { note: `${String(activities.data?.total ?? items.length)} movements` } : {})}
      actions={
        <Button variant="ghost" size="sm" onClick={onClose}>
          Close
        </Button>
      }
    >
      {!items ? (
        activities.isError ? (
          <LoadError what="The activities" />
        ) : (
          <Loading />
        )
      ) : items.length === 0 ? (
        <p className="text-fg-3">No movements for this customer in the period.</p>
      ) : (
        <Table>
          <thead>
            <tr>
              <th className={TH}>Date</th>
              <th className={TH}>Movement</th>
              <th className={cn(TH, R)}>Before</th>
              <th className={cn(TH, R)}>After</th>
              <th className={cn(TH, R)}>MRR change</th>
            </tr>
          </thead>
          <tbody>
            {items.map((a) => (
              <tr key={`${a.subscription_id}-${a.at}-${a.kind}`} className="group/row">
                <td className={cn(TD, 'text-fg-2')}>{dayLabel(a.at)}</td>
                <td className={TD}>
                  <MovementType kind={a.kind} />
                </td>
                <td className={cn(TD, R)}>{moneyFull(a.mrr_before_cents, a.currency ?? 'usd')}</td>
                <td className={cn(TD, R)}>{moneyFull(a.mrr_after_cents, a.currency ?? 'usd')}</td>
                <td className={cn(TD, R, deltaTone(a.mrr_delta_cents))}>
                  {moneySigned(a.mrr_delta_cents, a.currency ?? 'usd')}
                </td>
              </tr>
            ))}
          </tbody>
        </Table>
      )}
    </Panel>
  );
}
