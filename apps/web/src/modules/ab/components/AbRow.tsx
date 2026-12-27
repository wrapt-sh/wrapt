import { Link } from '@tanstack/react-router';
import { GRADE_LABEL, outcomeOf, signedPct } from '../format';
import type { AbSearch } from '../search-params';
import type { ExperimentSummary } from '../types';
import { StatusPill } from './StatusPill';

/** The result of a row in words: the lift, its 95% interval and whether it is interim. */
export function rowResult(e: ExperimentSummary): { text: string; title: string } | null {
  const p = e.primary_result;
  if (!p) return null;
  const interval = `${signedPct(p.ci_low, 0)} to ${signedPct(p.ci_high, 0)}`;
  return {
    text: signedPct(p.lift),
    title: `Lift ${signedPct(p.lift)}, 95% interval ${interval}, ${GRADE_LABEL[p.grade]}`,
  };
}

/**
 * One row of the list (mockup `.li`): the key and title; below, the status pill, the lift with its
 * interval and `Interim` or `Decision-grade`, an alert mark, and the task that proposed it.
 */
export function AbRow({
  item,
  selected,
  search,
}: {
  item: ExperimentSummary;
  selected: boolean;
  search: AbSearch;
}) {
  const result = rowResult(item);
  return (
    <Link
      to="/ab/$ref"
      params={{ ref: item.key }}
      search={{ ...(search.tab ? { tab: search.tab } : {}) }}
      aria-current={selected ? 'page' : undefined}
      data-ab-key={item.key}
      className="group/row flex w-full min-w-0 flex-col gap-1 border-l-2 border-l-transparent px-4 py-2.5 text-left hover:bg-hover aria-[current=page]:bg-selected"
    >
      <span className="flex min-w-0 items-center gap-2">
        <span className="font-mono text-xs font-medium text-fg-3 tabular-nums">{item.key}</span>
        <span data-slot="ab-title" className="min-w-0 flex-1 truncate font-medium">
          {item.title}
        </span>
      </span>
      <span className="flex min-w-0 flex-wrap items-center gap-2 text-sm text-fg-3 group-aria-[current=page]/row:text-fg-2">
        <StatusPill status={item.status} decision={outcomeOf(item)} />
        {result && item.primary_result ? (
          <span title={result.title} data-slot="ab-result">
            {result.text}
            {' · '}
            {GRADE_LABEL[item.primary_result.grade]}
          </span>
        ) : null}
        {item.has_alert ? <span className="text-warn-ink">Alert</span> : null}
        <span className="flex-1" />
        <span className="font-mono text-xs" title={item.origin_task.title}>
          {item.origin_task.key}
        </span>
      </span>
    </Link>
  );
}
