import { describe, expect, it } from 'vitest';
import {
  addDays,
  barOf,
  calendarRange,
  defaultRange,
  monthColumns,
  pipsOf,
  rangeFiltersOf,
  todayPosition,
  unsupportedFilterNote,
} from './calendar-model';
import type { CalendarItem } from './types';

const item = (over: Partial<CalendarItem> = {}): CalendarItem => ({
  key: 'MC-1',
  name: 'Pilot',
  type: 'paid_ads',
  status: 'live',
  owner: { id: 'u-sofia', name: 'Sofia Reyes', handle: '@sreyes' },
  start: '2026-10-01',
  end: '2026-10-31',
  markers: [],
  pins: [],
  ...over,
});

describe('range', () => {
  it('defaults to two months back and four ahead, whole months', () => {
    expect(defaultRange('2026-11-02')).toEqual({ from: '2026-09-01', to: '2027-03-31' });
  });

  it('crosses a year end', () => {
    expect(defaultRange('2026-01-15')).toEqual({ from: '2025-11-01', to: '2026-05-31' });
  });

  it('uses the URL range when both ends are set', () => {
    expect(calendarRange({ from: '2026-01-10', to: '2026-03-05' }, '2026-11-02')).toEqual({
      from: '2026-01-10',
      to: '2026-03-05',
    });
  });

  it('fills the missing end from the given one', () => {
    expect(calendarRange({ from: '2026-01-10' }, '2026-11-02')).toEqual({
      from: '2026-01-10',
      to: '2026-07-31',
    });
    expect(calendarRange({ to: '2026-06-30' }, '2026-11-02')).toEqual({
      from: '2025-12-01',
      to: '2026-06-30',
    });
  });

  it('falls back to the default window without a range, or with one that ends first', () => {
    expect(calendarRange({}, '2026-11-02')).toEqual(defaultRange('2026-11-02'));
    expect(calendarRange({ from: '2026-05-01', to: '2026-04-01' }, '2026-11-02')).toEqual(
      defaultRange('2026-11-02'),
    );
  });

  it('keeps a long range inside the 800 days the server accepts', () => {
    const range = calendarRange({ from: '2020-01-01', to: '2026-01-01' }, '2026-11-02');
    expect(range.from).toBe('2020-01-01');
    expect(range.to).toBe(addDays('2020-01-01', 799));
  });
});

describe('month columns', () => {
  it('has one column per month, with the year on January, and widths that sum to 100', () => {
    const columns = monthColumns('2026-11-01', '2027-02-28');
    expect(columns.map((c) => c.label)).toEqual(['Nov', 'Dec', 'Jan 2027', 'Feb']);
    expect(columns[0]?.left).toBe(0);
    const last = columns.at(-1);
    expect((last?.left ?? 0) + (last?.width ?? 0)).toBeCloseTo(100, 6);
  });

  it('clamps the first and last column to a range that starts and ends mid-month', () => {
    const columns = monthColumns('2026-10-16', '2026-11-15');
    expect(columns).toHaveLength(2);
    expect(columns[0]?.left).toBe(0);
    expect(columns[0]?.width).toBeCloseTo((16 / 31) * 100, 6);
    expect(columns[1]?.width).toBeCloseTo((15 / 31) * 100, 6);
  });

  it('puts a grid line at each month start after the first day', () => {
    const columns = monthColumns('2026-11-01', '2027-01-31');
    expect(columns.filter((c) => c.line).map((c) => c.start)).toEqual(['2026-12-01', '2027-01-01']);
  });
});

describe('today line', () => {
  it('sits at the day inside the range', () => {
    expect(todayPosition('2026-11-16', '2026-11-01', '2026-11-30')).toBeCloseTo((15 / 30) * 100, 6);
  });

  it('is absent outside the range', () => {
    expect(todayPosition('2026-12-01', '2026-11-01', '2026-11-30')).toBeNull();
    expect(todayPosition('2026-10-31', '2026-11-01', '2026-11-30')).toBeNull();
  });
});

describe('bars', () => {
  it('positions a bar by its days, the end day included', () => {
    const bar = barOf(item({ start: '2026-11-11', end: '2026-11-20' }), '2026-11-01', '2026-11-30');
    expect(bar?.left).toBeCloseTo((10 / 30) * 100, 6);
    expect(bar?.width).toBeCloseTo((10 / 30) * 100, 6);
    expect(bar?.open).toBe(false);
  });

  it('clamps a bar that starts before or ends after the range', () => {
    const bar = barOf(item({ start: '2026-10-01', end: '2026-12-31' }), '2026-11-01', '2026-11-30');
    expect(bar?.left).toBe(0);
    expect(bar?.width).toBeCloseTo(100, 6);
  });

  it('gives a one-day bar a minimum width', () => {
    const bar = barOf(item({ start: '2026-06-11', end: '2026-06-11' }), '2026-01-01', '2026-12-31');
    expect(bar?.width).toBe(1.2);
  });

  it('keeps the minimum width inside the track at the right edge', () => {
    const bar = barOf(item({ start: '2026-12-31', end: '2026-12-31' }), '2026-01-01', '2026-12-31');
    expect((bar?.left ?? 0) + (bar?.width ?? 0)).toBeCloseTo(100, 6);
  });

  it('draws a campaign with no end as an open bar to the right edge', () => {
    const bar = barOf(item({ start: '2026-11-16', end: null }), '2026-11-01', '2026-11-30');
    expect(bar?.open).toBe(true);
    expect((bar?.left ?? 0) + (bar?.width ?? 0)).toBeCloseTo(100, 6);
  });

  it('marks draft and planned campaigns as plans', () => {
    expect(barOf(item({ status: 'draft' }), '2026-10-01', '2026-10-31')?.plan).toBe(true);
    expect(barOf(item({ status: 'planned' }), '2026-10-01', '2026-10-31')?.plan).toBe(true);
    expect(barOf(item({ status: 'live' }), '2026-10-01', '2026-10-31')?.plan).toBe(false);
  });

  it('has no bar without a start, or entirely outside the range', () => {
    expect(barOf(item({ start: null }), '2026-10-01', '2026-10-31')).toBeNull();
    const after = item({ start: '2026-12-01', end: '2026-12-31' });
    const before = item({ start: '2026-08-01', end: '2026-08-31' });
    expect(barOf(after, '2026-10-01', '2026-10-31')).toBeNull();
    expect(barOf(before, '2026-10-01', '2026-10-31')).toBeNull();
  });
});

describe('markers and pins', () => {
  it('places launch and stop on the first lane, the rest on the second', () => {
    const pips = pipsOf(
      item({
        markers: [
          { kind: 'launch', date: '2026-10-06', label: 'Launch', window: null },
          { kind: 'readout', date: '2026-11-05', label: '30-day readout', window: 'launch_30' },
          { kind: 'goal_due', date: '2026-10-20', label: 'Goal due', window: null },
          { kind: 'stop', date: '2026-10-25', label: 'Stop', window: null },
        ],
        pins: [
          { kind: 'access_start', date: '2026-10-12', label: 'Acme: access', partner_key: 'p1' },
          { kind: 'published', date: '2026-10-22', label: 'Acme: published', partner_key: 'p1' },
        ],
      }),
      '2026-10-01',
      '2026-11-30',
    );
    expect(pips.map((p) => [p.shape, p.lane, p.date])).toEqual([
      ['launch', 0, '2026-10-06'],
      ['access', 1, '2026-10-12'],
      ['goal', 1, '2026-10-20'],
      ['pub', 1, '2026-10-22'],
      ['stop', 0, '2026-10-25'],
      ['readout', 1, '2026-11-05'],
    ]);
  });

  it('names each marker with its label and day, and a title with the same words', () => {
    const [pip] = pipsOf(
      item({ markers: [{ kind: 'launch', date: '2026-10-06', label: 'Launch', window: null }] }),
      '2026-10-01',
      '2026-10-31',
    );
    expect(pip?.name).toBe('Launch, Oct 6');
    expect(pip?.title).toBe('Launch: Oct 6');
  });

  it('merges pins of the same day and lane into one that lists every label', () => {
    const pips = pipsOf(
      item({
        markers: [{ kind: 'goal_due', date: '2026-10-20', label: 'Goal due', window: null }],
        pins: [
          { kind: 'access_start', date: '2026-10-20', label: 'Acme: access', partner_key: 'p1' },
          { kind: 'access_start', date: '2026-10-20', label: 'Beta: access', partner_key: 'p2' },
        ],
      }),
      '2026-10-01',
      '2026-10-31',
    );
    expect(pips).toHaveLength(1);
    expect(pips[0]?.count).toBe(3);
    expect(pips[0]?.name).toBe('Goal due, Acme: access, Beta: access, Oct 20');
  });

  it('keeps pins of different days or lanes apart', () => {
    const pips = pipsOf(
      item({
        markers: [
          { kind: 'launch', date: '2026-10-06', label: 'Launch', window: null },
          { kind: 'readout', date: '2026-10-06', label: '30-day readout', window: 'launch_30' },
        ],
      }),
      '2026-10-01',
      '2026-10-31',
    );
    expect(pips).toHaveLength(2);
  });

  it('drops a marker outside the range', () => {
    expect(
      pipsOf(
        item({ markers: [{ kind: 'stop', date: '2027-01-05', label: 'Stop', window: null }] }),
        '2026-10-01',
        '2026-10-31',
      ),
    ).toEqual([]);
  });
});

describe('server filters', () => {
  it('turns the URL filters into repeatable lists and resolves @me', () => {
    expect(
      rangeFiltersOf({ status: 'live,paused', type: 'webinar', owner: '@me' }, 'u-sofia'),
    ).toEqual({ status: ['live', 'paused'], type: ['webinar'], owner: ['u-sofia'] });
    expect(rangeFiltersOf({ owner: 'u-marcus' }, 'u-sofia')).toEqual({
      status: undefined,
      type: undefined,
      owner: ['u-marcus'],
    });
  });

  it('says in one line which filters the view ignores', () => {
    expect(unsupportedFilterNote({}, 'calendar')).toBeUndefined();
    expect(unsupportedFilterNote({ status: 'live', type: 'event' }, 'calendar')).toBeUndefined();
    expect(unsupportedFilterNote({ channel: 'LinkedIn' }, 'calendar')).toBe(
      'The channel filter does not apply to the calendar and is ignored.',
    );
    expect(unsupportedFilterNote({ q: 'pilot' }, 'portfolio')).toBe(
      'The text filter does not apply to the portfolio and is ignored.',
    );
    expect(unsupportedFilterNote({ q: 'pilot', channel: 'Email' }, 'portfolio')).toBe(
      'The channel and text filters do not apply to the portfolio and are ignored.',
    );
  });
});
