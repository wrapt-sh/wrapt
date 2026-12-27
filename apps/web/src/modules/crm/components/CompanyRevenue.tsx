import { Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { CircleDollarSign } from 'lucide-react';
import { companyRevenueQuery } from '../api';
import { fmtDay } from '../format';
import type { RevenueTotal } from '../types';
import { mrrText } from './deal-card-format';
import { Dsec } from './Dsec';
import { PanelError } from './PanelError';

/** The API's billing intervals in the mockup's words. */
const INTERVAL: Record<string, string> = { month: 'monthly', year: 'annual' };

/** "Team, annual · 150 seats · paying since Sep 22": the parts the totals have. */
function detail(total: RevenueTotal): string {
  const plan = [
    total.plans.join(', '),
    total.intervals.map((i) => INTERVAL[i] ?? i).join(', '),
  ].filter((part) => part !== '');
  return [
    plan.length > 0 ? plan.join(', ') : null,
    total.seats > 0 ? `${String(total.seats)} ${total.seats === 1 ? 'seat' : 'seats'}` : null,
    total.paying_since ? `paying since ${fmtDay(total.paying_since)}` : null,
  ]
    .filter((part): part is string => part !== null)
    .join(' · ');
}

/**
 * The drawer's Revenue section (mockup `drawerCompany`, CC5b P-D3): "$X MRR · plan, interval ·
 * N seats · paying since D" and the newest movements. Without `dc:revenue` it reads "Revenue
 * hidden"; a company that pays nothing draws no section. While the Revenue plugin is off the
 * figures stay but read "Revenue is off; figures from D". The mockup's Open button waits for the
 * Revenue module (an intentional difference).
 */
export function CompanyRevenue({ company }: { company: string }) {
  const query = useQuery(companyRevenueQuery(company));
  const revenue = query.data;
  if (query.isError)
    return (
      <Dsec title="Revenue">
        <PanelError
          what="Revenue"
          error={query.error}
          onRetry={() => {
            void query.refetch();
          }}
        />
      </Dsec>
    );
  if (!revenue || revenue.state === 'none') return null;
  if (revenue.state === 'hidden')
    return (
      <Dsec title="Revenue">
        <span className="text-fg-3">Revenue hidden</span>
      </Dsec>
    );
  return (
    <Dsec title="Revenue">
      {revenue.stale_since ? (
        <span className="text-fg-3">
          Revenue is off; figures from {fmtDay(revenue.stale_since)}
        </span>
      ) : null}
      {revenue.totals.map((total) => (
        <div
          key={total.currency}
          className="flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-[7px] text-[12.5px]"
        >
          <Icon icon={CircleDollarSign} size={14} className="flex-none text-fg-3" />
          <span className="min-w-0 flex-1">
            <b className="font-semibold">{mrrText(total)} MRR</b>
            {detail(total) === '' ? '' : ` · ${detail(total)}`}
          </span>
        </div>
      ))}
      {revenue.movements.map((m) => (
        <div key={m.id} className="pl-0.5 text-xs text-fg-3">
          {fmtDay(m.occurred_at)}: {m.text ?? ''}
        </div>
      ))}
    </Dsec>
  );
}
