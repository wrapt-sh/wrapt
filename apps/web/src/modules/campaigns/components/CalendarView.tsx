import { toApiError } from '@wrapt/api-client/query';
import { Button, cn } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import type { CSSProperties } from 'react';
import { useCurrentUser } from '@/shell/sdk';
import { calendarQuery } from '../api';
import {
  barOf,
  calendarRange,
  monthColumns,
  pipsOf,
  rangeFiltersOf,
  todayOf,
  todayPosition,
  unsupportedFilterNote,
  type PipShape,
} from '../calendar-model';
import { formatDay, formatRange, TYPE_COLOR, TYPE_LABEL, typeLabel } from '../model';
import type { CampaignsSearch } from '../search-params';
import type { CalendarItem } from '../types';

/** Marker shapes of the mockup's `.cp-mk.*`: the shape and colour say the kind. */
const PIP_SHAPE: Readonly<Record<PipShape, string>> = {
  launch: 'size-[9px] rounded-full bg-good',
  stop: 'size-[9px] rounded-[2px] bg-bad',
  readout: 'size-[9px] rotate-45 bg-accent',
  goal: 'size-[9px] rounded-[2px_2px_2px_0] bg-warn',
  access: 'size-2 rounded-[50%_50%_50%_0] bg-s3',
  pub: 'size-2 rotate-180 rounded-[50%_50%_50%_0] bg-s4',
};

/** The legend's flat versions of the same shapes (mockup `.cp-mk-legend .cp-mk`). */
const LEGEND_SHAPE: Readonly<Record<PipShape, string>> = {
  launch: 'rounded-full bg-good',
  stop: 'rounded-[2px] bg-bad',
  readout: 'rotate-45 bg-accent',
  goal: 'rounded-[2px] bg-warn',
  access: 'rounded-full bg-s3',
  pub: 'rounded-full bg-s4',
};

const LEGEND: readonly (readonly [PipShape, string])[] = [
  ['launch', 'Launch'],
  ['stop', 'Stop'],
  ['readout', 'Readout due'],
  ['goal', 'Goal due'],
  ['access', 'Partner access granted'],
  ['pub', 'Partner published'],
];

const FOCUS = 'focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent';

/** The dashed look of a planned bar, drawn from the bar's own `--c` so no colour literal is needed. */
const DASHED_BACKGROUND =
  'repeating-linear-gradient(135deg, var(--c) 0 6px, color-mix(in oklab, var(--c) 70%, transparent) 6px 12px)';

function Row({
  item,
  from,
  to,
  onOpen,
}: {
  item: CalendarItem;
  from: string;
  to: string;
  onOpen: (key: string) => void;
}) {
  const bar = barOf(item, from, to);
  const open = (): void => {
    onOpen(item.key);
  };
  const color = TYPE_COLOR[item.type];
  return (
    <li className="grid min-h-[34px] grid-cols-[230px_minmax(0,1fr)] items-center border-t border-line">
      <button
        type="button"
        aria-label={`${item.key} ${item.name}`}
        className={cn(
          'flex min-w-0 items-center gap-2 pr-2.5 text-left text-[12.5px] hover:underline',
          FOCUS,
        )}
        onClick={open}
      >
        <span className="font-mono text-fg-3">{item.key}</span>
        <span className="truncate">{item.name}</span>
      </button>
      <div className="relative h-full min-h-[30px]">
        {bar === null ? null : (
          <button
            type="button"
            data-plan={bar.plan}
            data-open={bar.open}
            aria-label={`${item.name}, ${typeLabel(item.type)}, ${formatRange(item.start, item.end)}`}
            title={`${item.name}: ${item.start === null ? '' : formatDay(item.start)} to ${
              item.end === null ? 'open' : formatDay(item.end)
            }`}
            className={cn(
              'absolute top-1.5 h-5 overflow-hidden rounded-[5px] px-[7px] text-left text-[11px] font-medium whitespace-nowrap text-on-glyph',
              FOCUS,
            )}
            style={
              {
                left: `${String(bar.left)}%`,
                width: `${String(bar.width)}%`,
                '--c': color,
                background: bar.plan ? DASHED_BACKGROUND : 'var(--c)',
              } as CSSProperties
            }
            onClick={open}
          >
            {typeLabel(item.type)}
          </button>
        )}
        {pipsOf(item, from, to).map((pip) => (
          <button
            key={`${pip.date}|${String(pip.lane)}`}
            type="button"
            data-shape={pip.shape}
            aria-label={pip.name}
            title={pip.title}
            className={cn(
              'absolute z-[3] -ml-1 cursor-pointer border-[1.5px] border-bg p-0 hover:outline-2 hover:outline-accent',
              FOCUS,
              pip.lane === 0 ? 'top-px' : 'top-[22px]',
              PIP_SHAPE[pip.shape],
            )}
            style={{ left: `${String(pip.left)}%` }}
            onClick={open}
          />
        ))}
      </div>
    </li>
  );
}

/**
 * The Calendar view (mockup `cpCalendarTab`, CMP-FR-38): month columns, a today line, one bar per
 * campaign in its type colour (dashed while draft or planned) and small markers for launch,
 * stop, readouts, the goal date and partner access and publication. Read from the calendar
 * endpoint with the URL's type, status, owner and date range; channel and text filters are not
 * supported there and are said to be ignored, never applied locally.
 */
export function CalendarView({
  search,
  onOpen,
}: {
  search: CampaignsSearch;
  onOpen: (key: string) => void;
}) {
  const user = useCurrentUser();
  const { from, to } = calendarRange(search, todayOf());
  const query = useQuery(calendarQuery({ from, to, ...rangeFiltersOf(search, user.id) }));
  const note = unsupportedFilterNote(search, 'calendar');
  const data = query.data;
  const columns = monthColumns(from, to);
  const today = data === undefined ? null : todayPosition(data.today, from, to);
  return (
    <div className="flex flex-col gap-3 px-6 pt-4 pb-8">
      {note === undefined ? null : (
        <p role="note" className="text-sm text-fg-3">
          {note}
        </p>
      )}
      {query.isPending ? (
        <p role="status" className="text-md text-fg-3">
          Loading the calendar…
        </p>
      ) : query.isError ? (
        <div role="alert" className="flex flex-col items-start gap-2 text-md">
          <p className="text-bad-ink">
            Could not load the calendar. {toApiError(query.error).message}
          </p>
          <Button
            size="sm"
            onClick={() => {
              void query.refetch();
            }}
          >
            Try again
          </Button>
        </div>
      ) : (
        <section className="rounded-lg border border-line bg-surface p-4">
          <div className="relative flex flex-col">
            <div className="pointer-events-none absolute top-0 right-0 bottom-0 left-[230px]">
              {columns
                .filter((c) => c.line)
                .map((c) => (
                  <i
                    key={c.start}
                    aria-hidden="true"
                    className="absolute top-0 bottom-0 border-l border-line"
                    style={{ left: `${String(c.left)}%` }}
                  />
                ))}
              {today === null || data === undefined ? null : (
                <b
                  role="img"
                  aria-label={`Today, ${formatDay(data.today)}`}
                  className="absolute top-0 bottom-0 z-[2] border-l-2 border-accent"
                  style={{ left: `${String(today)}%` }}
                >
                  <span
                    aria-hidden="true"
                    className="absolute top-[-2px] left-1 rounded-[4px] bg-accent-soft px-[5px] text-[10.5px] font-semibold text-accent-ink"
                  >
                    Today
                  </span>
                </b>
              )}
            </div>
            <div className="grid min-h-[26px] grid-cols-[230px_minmax(0,1fr)] items-center text-[11.5px] text-fg-3">
              <span />
              <ol aria-label="Months" className="relative m-0 h-full min-h-[26px] list-none p-0">
                {columns.map((c) => (
                  <li
                    key={c.start}
                    className="absolute top-1 pl-1.5"
                    style={{ left: `${String(c.left)}%`, width: `${String(c.width)}%` }}
                  >
                    {c.label}
                  </li>
                ))}
              </ol>
            </div>
            {data !== undefined && data.items.length > 0 ? (
              <ul aria-label="Campaigns" className="m-0 list-none p-0">
                {data.items.map((item) => (
                  <Row key={item.key} item={item} from={from} to={to} onOpen={onOpen} />
                ))}
              </ul>
            ) : (
              <p className="border-t border-line py-6 text-center text-md text-fg-3">
                No campaigns in this date range.
              </p>
            )}
          </div>
          <ul
            aria-label="Campaign types"
            className="m-0 mt-3 flex list-none flex-wrap gap-x-3.5 gap-y-1 p-0 text-[12px] text-fg-2"
          >
            {(Object.keys(TYPE_LABEL) as (keyof typeof TYPE_LABEL)[]).slice(0, 9).map((type) => (
              <li key={type} className="inline-flex items-center gap-1.5">
                <i
                  aria-hidden="true"
                  className="size-2 flex-none rounded-[2px]"
                  style={{ background: TYPE_COLOR[type] }}
                />
                {TYPE_LABEL[type]}
              </li>
            ))}
          </ul>
          <ul
            aria-label="Marker legend"
            className="m-0 mt-1.5 flex list-none flex-wrap gap-x-3.5 gap-y-1 p-0 text-[12px] text-fg-2"
          >
            {LEGEND.map(([shape, label]) => (
              <li key={shape} className="inline-flex items-center">
                <i
                  aria-hidden="true"
                  className={cn('mr-1.5 inline-block size-[9px]', LEGEND_SHAPE[shape])}
                />
                {label}
              </li>
            ))}
          </ul>
          {data !== undefined && data.undated > 0 ? (
            <p className="mt-3 text-sm text-fg-3">
              {data.undated === 1
                ? '1 campaign without a start date is not shown.'
                : `${String(data.undated)} campaigns without a start date are not shown.`}
            </p>
          ) : null}
        </section>
      )}
    </div>
  );
}
