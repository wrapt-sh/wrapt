import { Tooltip, TooltipContent, TooltipTrigger } from '@wrapt/ui';
import type { ReactNode } from 'react';
import { moneyIn, perMonth } from '../format';
import type { BoardColumn } from '../types';
import { columnTooltip } from './deal-card-format';
import { StageRename } from './StageRename';

type Header = Pick<BoardColumn, 'key' | 'name' | 'kind' | 'count' | 'value_cents'> &
  Partial<Pick<BoardColumn, 'total_cents' | 'weighted_cents' | 'one_time_cents' | 'without_value'>>;

/**
 * The column header (mockup `.kcol-h` and `.kcol-sub`, `crmColumnSub`): the name (double-click
 * renames it), the count and, except on Lost, the monthly value (MRR) with a tooltip that counts
 * the cards without a value. Below it the stage's win probability ("Counted in full" on Won) with
 * the weighted monthly value on an open stage, the one-time total when there is one, and the cards
 * without a value. The probability comes from the pipeline's pricing rule; the figures are the
 * server's column totals.
 */
export function ColumnHeader({
  column,
  currency = 'USD',
  winPercent,
  readOnly = false,
}: {
  column: Header;
  /** The pipeline's currency. */
  currency?: string;
  /** The open stage's win probability in percent (`pricing.stage_probabilities`). */
  winPercent?: number | undefined;
  readOnly?: boolean;
}) {
  const total = column.total_cents ?? column.value_cents;
  const weighted = column.weighted_cents ?? 0;
  const oneTime = column.one_time_cents ?? 0;
  const without = column.without_value ?? 0;
  const showSum = column.kind !== 'lost' && total > 0;
  const parts: ReactNode[] = [];
  if (column.kind === 'won') parts.push(<span key="lead">Counted in full</span>);
  else if (winPercent !== undefined)
    parts.push(<span key="lead">{`${String(winPercent)}% win`}</span>);
  if (column.kind === 'open' && total > 0)
    parts.push(
      <span key="weighted" className="font-mono">
        {perMonth(weighted, currency, true)} weighted
      </span>,
    );
  if (oneTime > 0)
    parts.push(
      <span key="one" className="font-mono">
        {moneyIn(oneTime, currency, true)} one-time
      </span>,
    );
  if (without > 0) parts.push(<span key="without">{String(without)} without a value</span>);
  return (
    <div>
      <div className="flex h-7.5 items-center gap-2 px-1.5">
        <h2 className="flex h-7.5 items-center gap-2 text-base font-medium">
          <StageRename stage={column.key} name={column.name} disabled={readOnly} />{' '}
          <span className="font-mono text-2xs font-normal text-fg-2" aria-live="polite">
            {column.count}
          </span>
        </h2>
        <span className="flex-1" />
        {showSum && (
          <Tooltip>
            <TooltipTrigger className="cursor-default font-mono text-2xs font-normal text-fg-2 outline-offset-2 focus-visible:outline-2 focus-visible:outline-accent">
              {perMonth(total, currency, true)}
            </TooltipTrigger>
            <TooltipContent>{columnTooltip(column, currency)}</TooltipContent>
          </Tooltip>
        )}
      </div>
      {column.kind !== 'lost' && parts.length > 0 ? (
        <div className="flex flex-wrap items-center gap-1.5 px-1.5 pb-0.5 text-2xs text-fg-2">
          {parts.flatMap((part, index) =>
            index === 0
              ? [part]
              : [<span key={`gap-${String(index)}`} className="flex-1" aria-hidden />, part],
          )}
        </div>
      ) : null}
    </div>
  );
}
