import { describe, expect, it } from 'vitest';
import {
  billingLabel,
  dayEnd,
  dayStart,
  relativeTime,
  checksBadge,
  effectiveSource,
  monthFull,
  monthLong,
  monthShort,
  moneyAxis,
  moneyCompact,
  moneyFull,
  moneySigned,
  nextSource,
  sourcesCombine,
  pctBp,
  previousMonthLong,
  signedPctBp,
  STALE_AFTER_MS,
  subtitle,
} from './format';

const NOW = Date.parse('2026-10-20T14:00:00Z');
const at = (minutesAgo: number) => new Date(NOW - minutesAgo * 60_000).toISOString();

describe('checksBadge (D21: yellow when older than 60 min or the checks fail)', () => {
  it('is green for fresh data with passing checks', () => {
    expect(checksBadge({ data_through: at(10) }, NOW).tone).toBe('ok');
    expect(checksBadge({ data_through: at(60) }, NOW).tone).toBe('ok');
  });

  it('is yellow once the data is more than 60 minutes old', () => {
    expect(
      checksBadge({ data_through: new Date(NOW - STALE_AFTER_MS - 1).toISOString() }, NOW),
    ).toEqual({ tone: 'warn', label: 'Data is stale' });
  });

  it('is yellow when the checks fail, however fresh the data', () => {
    expect(checksBadge({ data_through: at(1), checks_failing_since: at(30) }, NOW)).toEqual({
      tone: 'warn',
      label: 'Checks failing',
    });
  });

  it('is yellow without any data', () => {
    expect(checksBadge({ data_through: null }, NOW).tone).toBe('warn');
  });
});

describe('the source helpers', () => {
  it('reads the requested source, else the only one, else all', () => {
    expect(effectiveSource('eu', ['main', 'eu'])).toBe('eu');
    expect(effectiveSource('nope', ['main', 'eu'])).toBe('all');
    expect(effectiveSource(undefined, ['main'])).toBe('main');
    expect(effectiveSource('all', ['main'])).toBe('main');
  });

  it('cycles all, then each source, then all again', () => {
    expect(nextSource('all', ['main', 'eu'])).toBe('main');
    expect(nextSource('main', ['main', 'eu'])).toBe('eu');
    expect(nextSource('eu', ['main', 'eu'])).toBe('all');
  });

  it('offers all sources only when every source reports one currency (REV-FR-20)', () => {
    const usd = [
      { key: 'main', currency: 'usd' },
      { key: 'eu', currency: 'USD' },
    ];
    const mixed = [
      { key: 'main', currency: 'usd' },
      { key: 'eu', currency: 'eur' },
    ];
    expect(sourcesCombine(usd)).toBe(true);
    expect(sourcesCombine(mixed)).toBe(false);
    expect(effectiveSource(undefined, ['main', 'eu'], sourcesCombine(mixed))).toBe('main');
    expect(effectiveSource('all', ['main', 'eu'], false)).toBe('main');
    expect(effectiveSource('eu', ['main', 'eu'], false)).toBe('eu');
    expect(nextSource('main', ['main', 'eu'], false)).toBe('eu');
    expect(nextSource('eu', ['main', 'eu'], false)).toBe('main');
  });

  it('words the sub line with the refresh time when there is one', () => {
    expect(subtitle(null)).toBe('Stripe · replaces ChartMogul');
    expect(subtitle('2026-10-20T13:30:00Z')).toMatch(
      /^Stripe · replaces ChartMogul · refreshed \d{2}:\d{2}$/,
    );
  });
});

describe("money (the mockup's money, moneySigned and axis; amounts are cents)", () => {
  it('shows whole dollars in full and large amounts as thousands', () => {
    expect(moneyFull(5238000)).toBe('$52,380');
    expect(moneyFull(0)).toBe('$0');
    expect(moneyCompact(628560 * 100)).toBe('$628.6k');
    expect(moneyCompact(9800 * 100)).toBe('$9,800');
    expect(moneyCompact(12000 * 100)).toBe('$12k');
  });

  it("signs a movement with the mockup's minus sign", () => {
    expect(moneySigned(100000)).toBe('+$1,000');
    expect(moneySigned(-54000)).toBe('−$540');
    expect(moneySigned(0)).toBe('$0');
  });

  it('abbreviates the axis', () => {
    expect(moneyAxis(5000000)).toBe('$50K');
    expect(moneyAxis(-180000)).toBe('−$1.8K');
    expect(moneyAxis(0)).toBe('$0');
  });

  it('knows other currencies', () => {
    expect(moneyFull(123400, 'eur')).toBe('€1,234');
    expect(moneyFull(123400, 'sek')).toBe('SEK 1,234');
  });
});

describe('percentages (basis points)', () => {
  it('prints one decimal, signed for a change', () => {
    expect(pctBp(420)).toBe('4.2%');
    expect(pctBp(10270)).toBe('102.7%');
    expect(signedPctBp(1390)).toBe('+13.9%');
    expect(signedPctBp(-250)).toBe('−2.5%');
  });
});

describe('months', () => {
  it('names the month of an ISO day in UTC', () => {
    expect(monthShort('2026-10-01')).toBe('Oct');
    expect(monthLong('2026-10-01')).toBe('October');
    expect(monthFull('2026-10-01')).toBe('October 2026');
    expect(previousMonthLong('2026-10-01')).toBe('September');
    expect(previousMonthLong('2026-01-01')).toBe('December');
  });
});

describe('billingLabel', () => {
  it("maps the interval to the mockup's words", () => {
    expect(billingLabel('month')).toBe('Monthly');
    expect(billingLabel('quarter')).toBe('Quarterly');
    expect(billingLabel('year')).toBe('Annual');
    expect(billingLabel(null)).toBe('–');
  });
});

describe('segment and customer words (DT7c-b S3)', () => {
  it('describes a filter in words', async () => {
    const { filterWords } = await import('./format');
    expect(filterWords({})).toBe('Every customer');
    expect(filterWords({ plan: 'Team', interval: 'year' })).toBe('Plan Team · Annual');
    expect(filterWords({ seats_min: 20, mrr_min: 100_000 })).toBe('Seats ≥ 20 · MRR ≥ $1,000');
    expect(filterWords({ seats_min: 5, seats_max: 9, mapped: false })).toBe('Seats 5–9 · Unmapped');
    expect(filterWords({ cohort: '2026-09-01', mapped: true })).toBe(
      'Cohort September 2026 · Mapped',
    );
  });

  it('prints unit prices and averages', async () => {
    const { moneyUnit, countAvg, monthYearShort } = await import('./format');
    expect(moneyUnit(5000)).toBe('$50');
    expect(moneyUnit(1250)).toBe('$12.50');
    expect(countAvg(38)).toBe('38');
    expect(countAvg(37.46)).toBe('37.5');
    expect(monthYearShort('2026-10-01')).toBe('Oct 2026');
  });
});

describe('relativeTime and day bounds (S4)', () => {
  const now = Date.parse('2026-10-29T12:00:00Z');
  it('says how long ago, coarsely', () => {
    expect(relativeTime(null, now)).toBe('never');
    expect(relativeTime('2026-10-29T11:59:40Z', now)).toBe('just now');
    expect(relativeTime('2026-10-29T11:48:00Z', now)).toBe('12 min ago');
    expect(relativeTime('2026-10-29T09:00:00Z', now)).toBe('3 h ago');
    expect(relativeTime('2026-10-24T12:00:00Z', now)).toBe('5 d ago');
  });
  it('turns a day into the API timestamps', () => {
    expect(dayStart('2026-10-01')).toBe('2026-10-01T00:00:00Z');
    expect(dayEnd('2026-10-01')).toBe('2026-10-01T23:59:59Z');
  });
});
