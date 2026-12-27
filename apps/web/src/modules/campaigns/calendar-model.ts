import type { RangeFilters } from './api';
import { formatDay } from './model';
import { filtersOf, rangeOf, type CampaignsSearch } from './search-params';
import type { CalendarItem } from './types';

/*
 * The calendar's arithmetic (mockup `cpCalendarTab`): a date range cut into month columns, a
 * today line, a bar per campaign and small markers on two lanes. Every position is a percent of
 * the range, days counted in UTC so a time zone never moves a bar. Also the server filters both
 * range views send, and the one-line note for the filters they cannot apply.
 */

const DAY_MS = 86_400_000;
/** The server refuses a longer range (CM7a, section 2.2). */
export const MAX_RANGE_DAYS = 800;
const MIN_BAR = 1.2;
const MONTH_NAMES = [
  'Jan',
  'Feb',
  'Mar',
  'Apr',
  'May',
  'Jun',
  'Jul',
  'Aug',
  'Sep',
  'Oct',
  'Nov',
  'Dec',
];

const toTime = (iso: string): number => Date.parse(`${iso}T00:00:00Z`);
const toIso = (time: number): string => new Date(time).toISOString().slice(0, 10);

export const addDays = (iso: string, days: number): string => toIso(toTime(iso) + days * DAY_MS);
export const daysBetween = (from: string, to: string): number =>
  Math.round((toTime(to) - toTime(from)) / DAY_MS);

/** The first day of the month `offset` months from the one holding `iso`. */
function monthStart(iso: string, offset = 0): string {
  const d = new Date(toTime(iso));
  return toIso(Date.UTC(d.getUTCFullYear(), d.getUTCMonth() + offset, 1));
}

/** Today as `YYYY-MM-DD` in UTC. */
export const todayOf = (now: Date = new Date()): string => now.toISOString().slice(0, 10);

/** Two months back and four ahead, whole months: the window when the URL names none. */
export function defaultRange(today: string): { from: string; to: string } {
  return { from: monthStart(today, -2), to: addDays(monthStart(today, 5), -1) };
}

/**
 * The calendar's range: the URL's `from` and `to`, an open end filled with six months, no range
 * (or one that ends before it starts) the default window. Never longer than the server accepts.
 */
export function calendarRange(
  search: Pick<CampaignsSearch, 'from' | 'to'>,
  today: string,
): { from: string; to: string } {
  const { from, to } = rangeOf(search);
  if (from === undefined && to === undefined) return defaultRange(today);
  const start = from ?? monthStart(to ?? today, -6);
  const end = to ?? addDays(monthStart(start, 7), -1);
  const longest = addDays(start, MAX_RANGE_DAYS - 1);
  return { from: start, to: end > longest ? longest : end };
}

const clamp = (n: number): number => Math.min(100, Math.max(0, n));

/** Where `iso` falls in the range, 0 to 100 (the range's last day included). */
function position(iso: string, from: string, to: string): number {
  return clamp((daysBetween(from, iso) / (daysBetween(from, to) + 1)) * 100);
}

export interface MonthColumn {
  /** The month's first day. */
  start: string;
  label: string;
  left: number;
  width: number;
  /** Whether a grid line marks its start (every month but one that opens the range). */
  line: boolean;
}

/** The month columns of the range: "Nov", and "Jan 2027" on a January. */
export function monthColumns(from: string, to: string): MonthColumn[] {
  const columns: MonthColumn[] = [];
  for (let m = monthStart(from); m <= to; m = monthStart(m, 1)) {
    const left = position(m < from ? from : m, from, to);
    const right = position(monthStart(m, 1), from, to);
    const month = Number(m.slice(5, 7));
    columns.push({
      start: m,
      label: `${MONTH_NAMES[month - 1] ?? ''}${month === 1 ? ` ${m.slice(0, 4)}` : ''}`,
      left,
      width: right - left,
      line: m > from,
    });
  }
  return columns;
}

/** The today line's place, or `null` when today is outside the range. */
export function todayPosition(today: string, from: string, to: string): number | null {
  return today < from || today > to ? null : position(today, from, to);
}

export interface Bar {
  left: number;
  width: number;
  /** Draft and planned campaigns are drawn dashed. */
  plan: boolean;
  /** No end date: the bar runs to the right edge. */
  open: boolean;
}

/** A campaign's bar, clamped to the range; `null` without a start or outside the range. */
export function barOf(item: CalendarItem, from: string, to: string): Bar | null {
  if (item.start === null) return null;
  const end = item.end ?? to;
  if (item.start > to || end < from) return null;
  const start = item.start < from ? from : item.start;
  const last = end > to ? to : end;
  const left = position(start, from, to);
  const right = position(addDays(last, 1), from, to);
  const width = Math.max(MIN_BAR, right - left);
  return {
    left: Math.min(left, 100 - width),
    width,
    plan: item.status === 'draft' || item.status === 'planned',
    open: item.end === null,
  };
}

export type PipShape = 'launch' | 'stop' | 'readout' | 'goal' | 'access' | 'pub';

/** Painting order within one day: the first shape of a merged marker is the one drawn. */
const SHAPES: readonly PipShape[] = ['launch', 'stop', 'readout', 'goal', 'access', 'pub'];

const MARKER_SHAPE = {
  launch: 'launch',
  stop: 'stop',
  readout: 'readout',
  goal_due: 'goal',
} as const;
const PIN_SHAPE = { access_start: 'access', access_expiry: 'access', published: 'pub' } as const;

export interface Pip {
  date: string;
  /** 0: launch and stop on the bar's line; 1: everything else on the line below. */
  lane: 0 | 1;
  shape: PipShape;
  left: number;
  /** How many markers and pins of that day and lane it stands for. */
  count: number;
  labels: string[];
  /** The accessible name: the labels and the day. */
  name: string;
  /** The hover text: the labels, then the day. */
  title: string;
}

/** The markers and pins of a campaign inside the range, same-day same-lane ones merged. */
export function pipsOf(item: CalendarItem, from: string, to: string): Pip[] {
  const raw = [
    ...item.markers.map((m) => ({ shape: MARKER_SHAPE[m.kind], date: m.date, label: m.label })),
    ...item.pins.map((p) => ({ shape: PIN_SHAPE[p.kind], date: p.date, label: p.label })),
  ]
    .filter((p) => p.date >= from && p.date <= to)
    .sort(
      (a, b) => a.date.localeCompare(b.date) || SHAPES.indexOf(a.shape) - SHAPES.indexOf(b.shape),
    );
  const merged = new Map<string, typeof raw>();
  for (const p of raw) {
    const lane = p.shape === 'launch' || p.shape === 'stop' ? 0 : 1;
    const key = `${p.date}|${String(lane)}`;
    merged.set(key, [...(merged.get(key) ?? []), p]);
  }
  return [...merged.values()].map((group) => {
    const first = group[0];
    const date = first?.date ?? from;
    const shape = first?.shape ?? 'launch';
    const labels = group.map((p) => p.label);
    return {
      date,
      lane: shape === 'launch' || shape === 'stop' ? 0 : 1,
      shape,
      left: position(date, from, to),
      count: group.length,
      labels,
      name: `${labels.join(', ')}, ${formatDay(date)}`,
      title: `${labels.join(', ')}: ${formatDay(date)}`,
    };
  });
}

/**
 * The server filters of the range views: type, status and owner as repeatable lists (`@me` is the
 * signed-in person). Channel and text are not supported by the endpoints.
 */
export function rangeFiltersOf(search: CampaignsSearch, viewerId: string): RangeFilters {
  const { status, type, owner } = filtersOf(search);
  return {
    status,
    type,
    owner: owner === undefined ? undefined : [owner === '@me' ? viewerId : owner],
  };
}

/** The one line a range view shows while a filter it cannot apply is in the URL. */
export function unsupportedFilterNote(
  search: CampaignsSearch,
  view: 'calendar' | 'portfolio',
): string | undefined {
  const names = [
    ...(search.channel === undefined ? [] : ['channel']),
    ...(search.q === undefined ? [] : ['text']),
  ];
  if (names.length === 0) return undefined;
  return names.length === 1
    ? `The ${names[0] ?? ''} filter does not apply to the ${view} and is ignored.`
    : `The ${names.join(' and ')} filters do not apply to the ${view} and are ignored.`;
}
