import { describe, expect, it } from 'vitest';
import {
  formatCompact,
  formatDay,
  formatDayFull,
  formatNumber,
  percent,
  pp,
  signedPercent,
  toTime,
} from './format';

describe('formatNumber', () => {
  it('groups thousands and rounds', () => {
    expect(formatNumber(4480)).toBe('4,480');
    expect(formatNumber(2315.6)).toBe('2,316');
    expect(formatNumber(0)).toBe('0');
  });
});

describe('formatCompact', () => {
  it('shortens thousands for axis labels', () => {
    expect(formatCompact(0)).toBe('0');
    expect(formatCompact(900)).toBe('900');
    expect(formatCompact(1000)).toBe('1K');
    expect(formatCompact(1500)).toBe('1.5K');
    expect(formatCompact(12000)).toBe('12K');
  });
});

describe('day labels', () => {
  it('formats an ISO day in UTC', () => {
    expect(formatDay('2026-10-08')).toBe('Oct 8');
    expect(formatDayFull('2026-10-06')).toBe('Tue, Oct 6');
  });
});

describe('formatters (kit)', () => {
  it('formatCompact follows the mockup, with a true minus', () => {
    expect(formatCompact(902)).toBe('902');
    expect(formatCompact(1000)).toBe('1K');
    expect(formatCompact(1234)).toBe('1.2K');
    expect(formatCompact(12_400)).toBe('12K');
    expect(formatCompact(0.456)).toBe('0.46');
    expect(formatCompact(-1500)).toBe('−1.5K');
    expect(formatCompact(0)).toBe('0');
  });

  it('formatNumber groups thousands, rounds, takes decimals and a true minus', () => {
    expect(formatNumber(4480)).toBe('4,480');
    expect(formatNumber(2316.6)).toBe('2,317');
    expect(formatNumber(12.345, 2)).toBe('12.35');
    expect(formatNumber(-1200)).toBe('−1,200');
  });

  it('percent takes a ratio', () => {
    expect(percent(0.336)).toBe('33.6%');
    expect(percent(0.5, 0)).toBe('50%');
    expect(percent(-0.0001)).toBe('0.0%');
  });

  it('signedPercent always signs', () => {
    expect(signedPercent(0.128)).toBe('+12.8%');
    expect(signedPercent(-0.03)).toBe('−3.0%');
    expect(signedPercent(0)).toBe('+0.0%');
  });

  it('pp is a difference of ratios in percentage points', () => {
    expect(pp(0.055)).toBe('+5.5 pp');
    expect(pp(-0.012)).toBe('−1.2 pp');
  });
});

describe('dates (kit)', () => {
  it('reads a date-only string as a UTC calendar date in any zone', () => {
    expect(toTime('2026-10-08')).toBe(Date.UTC(2026, 9, 8));
    expect(formatDay('2026-10-08', { tz: 'America/Los_Angeles' })).toBe('Oct 8');
  });

  it('formats full dates by grain', () => {
    expect(formatDayFull('2026-10-05', { grain: 'week' })).toBe('Week of Oct 5');
    expect(formatDayFull('2026-10-08', { year: true })).toBe('Thu, Oct 8, 2026');
    expect(formatDayFull('2026-10-01', { grain: 'month' })).toBe('Oct 2026');
  });

  it('renders instants in the requested zone', () => {
    expect(formatDay('2026-10-08T01:00:00Z', { tz: 'America/Los_Angeles' })).toBe('Oct 7');
  });
});
