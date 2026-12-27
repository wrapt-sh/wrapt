import { AgentMark, Button, Icon, Popover, PopoverContent, PopoverTrigger } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Check, ListFilter } from 'lucide-react';
import { countsQuery, optionsQuery } from '../api';
import { filterLabel } from '../format';
import { inFixedOrder } from '../model-controls';
import { useThreadFilter } from '../hooks/use-thread-filter';
import { useThreadProject } from '../hooks/use-thread-project';

const OPTION =
  'flex min-h-7.5 w-full min-w-0 items-center gap-2 rounded-md px-2.25 py-1.25 text-left text-[13px] text-fg outline-offset-[-2px] hover:bg-hover focus-visible:bg-hover focus-visible:outline-2 focus-visible:outline-accent';

/** One row of "Show": the label, its count and a check on the chosen one (mockup `thp-opt`). */
function Choice({
  label,
  count,
  on,
  onClick,
}: {
  label: string;
  count: number | undefined;
  on: boolean;
  onClick: () => void;
}) {
  return (
    <button type="button" aria-pressed={on} className={OPTION} onClick={onClick}>
      <span className="min-w-0 flex-1">{label}</span>
      <span className="text-fg-3 tabular-nums">{count}</span>
      <span className="grid size-3.5 place-items-center">
        {on ? <Icon icon={Check} size={14} /> : null}
      </span>
    </button>
  );
}

/**
 * The list's filter button and its popover (mockup `filterPop`): *Show* (All threads, My threads),
 * *Agent* (one row per agent with its count, a toggle and *Only*) and, while a filter is on, "Show
 * all threads". The state is in the URL (`owner=me`, `agent=`).
 */
export function ThreadFilter() {
  const filter = useThreadFilter();
  const project = useThreadProject();
  const options = inFixedOrder(useQuery(optionsQuery()).data?.agents ?? []);
  // The totals of the whole list, and the per-agent counts within the chosen owner.
  const totals = useQuery(countsQuery(project)).data;
  const byAgent = useQuery(countsQuery(project, filter.mine ? { owner: filter.params.owner } : {}))
    .data?.by_agent;
  const ids = options.map((o) => o.agent);
  const label = filterLabel(filter.mine, filter.agents, options);
  const name = `Filter threads${label ? `: ${label}` : ''}`;
  return (
    <Popover>
      <PopoverTrigger
        aria-label={name}
        title={name}
        className={`relative grid size-8 flex-none cursor-pointer place-items-center rounded-md outline-offset-[-2px] hover:bg-hover hover:text-fg focus-visible:outline-2 focus-visible:outline-accent data-popup-open:bg-hover data-popup-open:text-fg ${filter.filtered ? 'text-fg' : 'text-fg-2'}`}
      >
        <Icon icon={ListFilter} size={16} />
        {filter.filtered ? (
          <span
            data-slot="filter-dot"
            className="absolute top-1.5 right-1.5 size-1.5 rounded-full bg-accent-ink shadow-[0_0_0_2px_var(--bg)]"
          />
        ) : null}
      </PopoverTrigger>
      <PopoverContent aria-label="Filter threads" align="end" className="w-62 gap-px p-1.25">
        <div className="px-2.25 pt-2 pb-1 text-[11.5px] font-medium text-fg-3">Show</div>
        <Choice
          label="All threads"
          count={totals ? totals.open + totals.finished : undefined}
          on={!filter.mine}
          onClick={() => {
            filter.setMine(false);
          }}
        />
        <Choice
          label="My threads"
          count={totals?.mine}
          on={filter.mine}
          onClick={() => {
            filter.setMine(true);
          }}
        />
        <div role="separator" className="-mx-1.25 my-1 h-px bg-line" />
        <div className="px-2.25 pt-2 pb-1 text-[11.5px] font-medium text-fg-3">Agent</div>
        {options.map((option) => {
          const on = filter.agents === undefined || filter.agents.includes(option.agent);
          return (
            <div key={option.agent} className="group/row relative flex">
              <button
                type="button"
                aria-pressed={on}
                className={`${OPTION} ${on ? '' : 'text-fg-2'}`}
                onClick={() => {
                  filter.toggleAgent(option.agent, ids);
                }}
              >
                <AgentMark
                  agent={option.agent}
                  label={option.label}
                  size="sm"
                  aria-hidden="true"
                  className={`size-4 ${on ? '' : 'opacity-40 grayscale'}`}
                />
                <span className="min-w-0 flex-1">{option.label}</span>
                <span className="text-fg-3 tabular-nums">{byAgent?.[option.agent]}</span>
                <span className="grid size-3.5 place-items-center">
                  {on ? <Icon icon={Check} size={14} /> : null}
                </span>
              </button>
              <button
                type="button"
                title={`Show only ${option.label}`}
                className="pointer-events-none absolute top-1/2 right-7.5 h-5.5 -translate-y-1/2 rounded-sm border border-line-2 bg-surface px-1.75 text-[11.5px] text-fg-2 opacity-0 group-hover/row:pointer-events-auto group-hover/row:opacity-100 hover:text-fg focus-visible:pointer-events-auto focus-visible:opacity-100"
                onClick={() => {
                  filter.only(option.agent);
                }}
              >
                Only
              </button>
            </div>
          );
        })}
        {filter.filtered ? (
          <div className="-mx-1.25 mt-1 -mb-1.25 flex justify-end border-t border-line px-3.5 pt-2 pb-2.25">
            <Button size="sm" onClick={filter.reset}>
              Show all threads
            </Button>
          </div>
        ) : null}
      </PopoverContent>
    </Popover>
  );
}
