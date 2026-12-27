import { describe, expect, it } from 'vitest';
import { summarizeSeries, summarizeSeriesSet } from './summary';

const days = (values: (number | null)[], start = '2026-09-21') =>
  values.map((y, i) => ({
    x: new Date(Date.parse(`${start}T00:00:00Z`) + i * 86_400_000).toISOString().slice(0, 10),
    y,
  }));

describe('summarizeSeries', () => {
  it('names the range, grain, min, max with its day and the last value', () => {
    const values = Array.from({ length: 29 }, (_, i) => 1000 + i * 10);
    values[5] = 902; // Sep 26
    values[17] = 4480; // Oct 8
    values[28] = 2316; // Oct 19
    expect(summarizeSeries({ label: 'Visitors', points: days(values), grain: 'day' })).toBe(
      'Visitors, Sep 21 – Oct 19, daily: min 902, max 4,480 (Oct 8), last 2,316.',
    );
  });

  it('skips nulls and uses the last value that exists', () => {
    expect(
      summarizeSeries({ label: 'Visitors', points: days([5, null, 9, null]), grain: 'day' }),
    ).toBe('Visitors, Sep 21 – Sep 24, daily: min 5, max 9 (Sep 23), last 9.');
  });

  it('says there is no data for an empty or all-null series', () => {
    expect(summarizeSeries({ label: 'Visitors', points: [], grain: 'day' })).toBe(
      'Visitors: no data.',
    );
    expect(summarizeSeries({ label: 'Visitors', points: days([null]), grain: 'day' })).toBe(
      'Visitors: no data.',
    );
  });

  it('uses the given value formatter', () => {
    expect(
      summarizeSeries({
        label: 'Rate',
        points: days([1, 2]),
        grain: 'day',
        format: (n) => `${String(n)}%`,
      }),
    ).toBe('Rate, Sep 21 – Sep 22, daily: min 1%, max 2% (Sep 22), last 2%.');
  });
});

describe('summarizeSeriesSet', () => {
  const weeks = ['2026-07-27', '2026-08-03', '2026-08-10', '2026-10-12'];
  const pts = (list: { x: string; y: number | null }[]) => list;

  it('writes the mockup activation summary', () => {
    const y = [24.1, 25.3, 26.2, 33.6];
    expect(
      summarizeSeriesSet({
        title: 'Activation rate',
        series: [
          {
            label: 'Activation rate',
            points: weeks.map((x, i) => ({ x, y: y[i] as number })),
          },
        ],
        format: (v) => `${v.toFixed(1)}%`,
        grain: 'week',
      }),
    ).toBe('Activation rate, Jul 27 – Oct 12, weekly: min 24.1%, max 33.6% (Oct 12), last 33.6%.');
  });

  it('ignores nulls and handles no data', () => {
    expect(
      summarizeSeriesSet({
        title: 'Visitors',
        series: [{ label: 'Visitors', points: pts([{ x: '2026-10-08', y: null }]) }],
      }),
    ).toBe('Visitors: no data.');
    expect(
      summarizeSeriesSet({
        title: 'Visitors',
        series: [
          {
            label: 'Visitors',
            points: pts([
              { x: '2026-10-07', y: 5 },
              { x: '2026-10-08', y: null },
              { x: '2026-10-09', y: 7 },
            ]),
          },
        ],
      }),
    ).toBe('Visitors, Oct 7 – Oct 9, daily: min 5, max 7 (Oct 9), last 7.');
  });

  it('gives each of several series its own clause', () => {
    const text = summarizeSeriesSet({
      title: 'Traffic',
      series: [
        {
          label: 'Visitors',
          points: pts([
            { x: '2026-10-07', y: 5 },
            { x: '2026-10-08', y: 9 },
          ]),
        },
        {
          label: 'Signups',
          points: pts([
            { x: '2026-10-07', y: 1 },
            { x: '2026-10-08', y: 2 },
          ]),
        },
      ],
    });
    expect(text).toContain(
      'Visitors min 5, max 9 (Oct 8), last 9; Signups min 1, max 2 (Oct 8), last 2.',
    );
  });

  it('adds the year when the range crosses years', () => {
    const text = summarizeSeriesSet({
      title: 'T',
      series: [
        {
          label: 'T',
          points: pts([
            { x: '2025-12-30', y: 1 },
            { x: '2026-01-02', y: 2 },
          ]),
        },
      ],
    });
    expect(text).toContain('Dec 30, 2025 – Jan 2, 2026');
  });
});
