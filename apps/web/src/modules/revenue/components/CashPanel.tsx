import { Button } from '@wrapt/ui';
import { moneyFull } from '../format';
import type { CashWindow } from '../types';
import { Panel } from './Panel';

/**
 * "Cash collected" on the Overview (mockup): the five windows, with the change of the last 30
 * days against the previous 30, and a button to the Cash flow tab. Cash is collected minus
 * refunds, so it runs ahead of MRR for annual and quarterly plans.
 */
export function CashPanel({
  windows,
  currency,
  onOpen,
}: {
  windows: readonly CashWindow[];
  currency: string;
  onOpen: () => void;
}) {
  const prev = windows.find((w) => w.key === 'prev30')?.net_cents ?? 0;
  return (
    <Panel
      title="Cash collected"
      actions={
        <Button variant="ghost" size="sm" onClick={onOpen}>
          Cash flow
        </Button>
      }
    >
      <div className="flex flex-col">
        {windows.map((w) => {
          const change =
            w.key === 'd30' && prev > 0 ? Math.round((w.net_cents / prev - 1) * 100) : null;
          return (
            <div
              key={w.key}
              className="flex min-w-0 items-center gap-2.5 border-t border-line py-2 first:border-t-0"
            >
              <span className="min-w-0 flex-1">{w.label}</span>
              <b className="font-semibold tabular-nums">{moneyFull(w.net_cents, currency)}</b>
              {change === null ? (
                <span className="w-[52px]" />
              ) : (
                <span
                  className={`w-[52px] text-right text-xs ${change < 0 ? 'text-bad-ink' : 'text-good-ink'}`}
                >
                  {`${change < 0 ? '−' : '+'}${String(Math.abs(change))}%`}
                </span>
              )}
            </div>
          );
        })}
      </div>
    </Panel>
  );
}
