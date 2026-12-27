import { ChevronLeft, ChevronRight } from 'lucide-react';
import { useEffect, useRef, useState, type KeyboardEvent } from 'react';
import { Icon } from '../glyphs/icon';
import { cn } from '../lib/cn';

/** A day as an ISO date string, `YYYY-MM-DD`. All the maths below runs in UTC, so no time zone shifts a day. */
const ISO = /^(\d{4})-(\d{2})-(\d{2})$/;

function toDate(iso: string): Date | null {
  const m = ISO.exec(iso);
  if (!m) return null;
  const date = new Date(Date.UTC(Number(m[1]), Number(m[2]) - 1, Number(m[3])));
  return toIso(date) === iso ? date : null;
}

function toIso(date: Date): string {
  return date.toISOString().slice(0, 10);
}

function addDays(iso: string, days: number): string {
  const date = toDate(iso) ?? new Date(0);
  date.setUTCDate(date.getUTCDate() + days);
  return toIso(date);
}

/** The same day in another month, clamped to that month's last day (31 Jan + 1 month = 28 Feb). */
function addMonths(iso: string, months: number): string {
  const date = toDate(iso) ?? new Date(0);
  const day = date.getUTCDate();
  date.setUTCDate(1);
  date.setUTCMonth(date.getUTCMonth() + months);
  const last = new Date(Date.UTC(date.getUTCFullYear(), date.getUTCMonth() + 1, 0)).getUTCDate();
  date.setUTCDate(Math.min(day, last));
  return toIso(date);
}

/** The browser's calendar day: local components, since `toISOString` would give the UTC day. */
function todayIso(): string {
  const now = new Date();
  const pad = (n: number, width: number) => String(n).padStart(width, '0');
  return `${pad(now.getFullYear(), 4)}-${pad(now.getMonth() + 1, 2)}-${pad(now.getDate(), 2)}`;
}

const WEEKDAYS = ['Mo', 'Tu', 'We', 'Th', 'Fr', 'Sa', 'Su'] as const;
const MONTH_FORMAT = new Intl.DateTimeFormat('en-US', {
  month: 'long',
  year: 'numeric',
  timeZone: 'UTC',
});
const DAY_FORMAT = new Intl.DateTimeFormat('en-US', {
  month: 'long',
  day: 'numeric',
  year: 'numeric',
  timeZone: 'UTC',
});

/** `Oct 30, 2026`, or the input unchanged when it is not an ISO date. */
export function formatCalendarDate(iso: string): string {
  const date = toDate(iso);
  return date
    ? new Intl.DateTimeFormat('en-US', {
        month: 'short',
        day: 'numeric',
        year: 'numeric',
        timeZone: 'UTC',
      }).format(date)
    : iso;
}

/** The 6 weeks (Monday first) that cover the month of `focused`. */
function monthGrid(focused: string): string[][] {
  const first = `${focused.slice(0, 7)}-01`;
  const lead = ((toDate(first)?.getUTCDay() ?? 1) + 6) % 7;
  const start = addDays(first, -lead);
  return Array.from({ length: 6 }, (_, week) =>
    Array.from({ length: 7 }, (_, day) => addDays(start, week * 7 + day)),
  );
}

export interface CalendarProps {
  /** The selected day (`YYYY-MM-DD`) or null. */
  value: string | null;
  /** Called with the day the user picked (click or Enter). */
  onSelect: (iso: string) => void;
  /** Today as `YYYY-MM-DD`; defaults to the browser's today. Tests and stories pass a fixed day. */
  today?: string | undefined;
  /** Move focus to the focused day on mount (use inside a popover). */
  focusOnMount?: boolean | undefined;
  className?: string | undefined;
}

/**
 * A month grid built from plain date maths. One day is in the tab order (the selected day, else
 * today); arrows move by a day or a week, PageUp/PageDown by a month, Home/End to the week's
 * Monday/Sunday, and Enter or Space picks the day.
 */
export function Calendar({ value, onSelect, today, focusOnMount, className }: CalendarProps) {
  const now = today !== undefined && toDate(today) ? today : todayIso();
  const start = value !== null && toDate(value) ? value : now;
  const [focused, setFocused] = useState(start);
  const grid = useRef<HTMLTableElement>(null);
  const moved = useRef(focusOnMount === true);

  useEffect(() => {
    if (!moved.current) return;
    moved.current = false;
    grid.current?.querySelector<HTMLElement>('button[tabindex="0"]')?.focus();
  }, [focused]);

  const go = (next: string) => {
    moved.current = true;
    setFocused(next);
  };

  const onKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    const keys: Record<string, string> = {
      ArrowLeft: addDays(focused, -1),
      ArrowRight: addDays(focused, 1),
      ArrowUp: addDays(focused, -7),
      ArrowDown: addDays(focused, 7),
      PageUp: addMonths(focused, -1),
      PageDown: addMonths(focused, 1),
      Home: addDays(focused, -(((toDate(focused)?.getUTCDay() ?? 1) + 6) % 7)),
      End: addDays(focused, 6 - (((toDate(focused)?.getUTCDay() ?? 1) + 6) % 7)),
    };
    const next = keys[event.key];
    if (next === undefined) return;
    event.preventDefault();
    go(next);
  };

  const month = focused.slice(0, 7);
  const heading = MONTH_FORMAT.format(toDate(focused) ?? new Date(0));
  return (
    <div data-slot="calendar" className={cn('flex w-64 flex-col gap-2', className)}>
      <div className="flex items-center justify-between">
        <button
          type="button"
          aria-label="Previous month"
          className="inline-flex size-control-sm items-center justify-center rounded-sm text-fg-2 hover:bg-hover hover:text-fg"
          onClick={() => {
            setFocused(addMonths(focused, -1));
          }}
        >
          <Icon icon={ChevronLeft} size={14} />
        </button>
        <div aria-live="polite" className="text-md font-semibold text-fg">
          {heading}
        </div>
        <button
          type="button"
          aria-label="Next month"
          className="inline-flex size-control-sm items-center justify-center rounded-sm text-fg-2 hover:bg-hover hover:text-fg"
          onClick={() => {
            setFocused(addMonths(focused, 1));
          }}
        >
          <Icon icon={ChevronRight} size={14} />
        </button>
      </div>
      <table ref={grid} role="grid" aria-label={heading} className="w-full border-collapse">
        <thead>
          <tr>
            {WEEKDAYS.map((day) => (
              <th key={day} scope="col" className="h-6 text-2xs font-medium text-fg-3">
                {day}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {monthGrid(focused).map((week) => (
            <tr key={week[0]}>
              {week.map((iso) => {
                const inMonth = iso.slice(0, 7) === month;
                const selected = iso === value;
                return (
                  <td
                    key={iso}
                    role="gridcell"
                    aria-selected={selected}
                    className="p-0.5 text-center"
                  >
                    <button
                      type="button"
                      tabIndex={iso === focused ? 0 : -1}
                      aria-label={DAY_FORMAT.format(toDate(iso) ?? new Date(0))}
                      aria-current={iso === now ? 'date' : undefined}
                      aria-pressed={selected}
                      data-outside={inMonth ? undefined : ''}
                      onKeyDown={onKeyDown}
                      onClick={() => {
                        onSelect(iso);
                      }}
                      className={cn(
                        'inline-flex size-7.5 items-center justify-center rounded-sm text-sm outline-none focus-visible:[box-shadow:var(--ring-focus)]',
                        inMonth ? 'text-fg' : 'text-fg-3',
                        iso === now && 'border border-accent',
                        selected ? 'bg-primary text-on-primary' : 'hover:bg-hover',
                      )}
                    >
                      {Number(iso.slice(8))}
                    </button>
                  </td>
                );
              })}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
