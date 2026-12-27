import { dayLabel, moneySigned, monthLong } from '../format';
import type { MovementRow } from '../types';
import { Panel, R, Table, TD, TH } from './Panel';
import { deltaTone, MovementType } from './parts';
import { cn } from '@wrapt/ui';

/**
 * Top wins (REV-FR-11): the largest new and expansion movements of the
 * period. The mockup's second row has the A/B panel here until Phase 5 (C10).
 */
export function TopWins({
  wins,
  to,
  currency,
}: {
  wins: readonly MovementRow[];
  to: string;
  currency: string;
}) {
  return (
    <Panel title="Top wins" note={`Largest new and expansion movements in ${monthLong(to)}`}>
      {wins.length === 0 ? (
        <p className="text-fg-3">No new or expansion movements in this period.</p>
      ) : (
        <Table>
          <thead>
            <tr>
              <th className={TH}>Date</th>
              <th className={TH}>Customer</th>
              <th className={TH}>Movement</th>
              <th className={cn(TH, R)}>MRR change</th>
            </tr>
          </thead>
          <tbody>
            {wins.map((w) => (
              <tr key={`${w.subscription_id}-${w.at}-${w.kind}`} className="group/row">
                <td className={cn(TD, 'text-fg-2')}>{dayLabel(w.at)}</td>
                <td className={TD}>{w.customer.name}</td>
                <td className={TD}>
                  <MovementType kind={w.kind} />
                </td>
                <td className={cn(TD, R, deltaTone(w.mrr_delta_cents))}>
                  {moneySigned(w.mrr_delta_cents, currency)}
                </td>
              </tr>
            ))}
          </tbody>
        </Table>
      )}
    </Panel>
  );
}
