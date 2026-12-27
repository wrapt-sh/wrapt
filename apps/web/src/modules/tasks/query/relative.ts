import type { Filter } from '../types';
import { localDate } from '../model/dates';
import { isRelative } from './dsl';
import { field } from './fields';

/** Calendar math uses UTC only as a container for the viewer's calendar parts. */
export function relativeDate(expression: string, now: Date, zone: string): string {
  if (!isRelative(expression)) throw new Error(`Invalid relative date: ${expression}`);
  const today = new Date(`${localDate(now, zone)}T00:00:00Z`);
  switch (expression) {
    case 'today':
      break;
    case 'yesterday':
      today.setUTCDate(today.getUTCDate() - 1);
      break;
    case 'tomorrow':
      today.setUTCDate(today.getUTCDate() + 1);
      break;
    case 'start_of_week':
      today.setUTCDate(today.getUTCDate() - ((today.getUTCDay() + 6) % 7));
      break;
    case 'end_of_week':
      today.setUTCDate(today.getUTCDate() + ((7 - today.getUTCDay()) % 7));
      break;
    case 'start_of_month':
      today.setUTCDate(1);
      break;
    default: {
      const n = Number(expression.slice(0, -1));
      const unit = expression.slice(-1);
      if (unit === 'd' || unit === 'w')
        today.setUTCDate(today.getUTCDate() + n * (unit === 'w' ? 7 : 1));
      else {
        const day = today.getUTCDate();
        today.setUTCDate(1);
        if (unit === 'm') today.setUTCMonth(today.getUTCMonth() + n);
        else today.setUTCFullYear(today.getUTCFullYear() + n);
        const last = new Date(today);
        last.setUTCMonth(last.getUTCMonth() + 1, 0);
        today.setUTCDate(Math.min(day, last.getUTCDate()));
      }
    }
  }
  if (
    !Number.isFinite(today.getTime()) ||
    today.getUTCFullYear() < 0 ||
    today.getUTCFullYear() > 9999
  )
    throw new Error('The relative value is outside the supported dates');
  return today.toISOString().slice(0, 10);
}

function midnight(date: string, zone: string): string {
  const target = new Date(`${date}T00:00:00Z`).getTime();
  const formatter = new Intl.DateTimeFormat('en-US', {
    timeZone: zone,
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
    hourCycle: 'h23',
  });
  const localTime = (instant: number): number => {
    const parts = formatter.formatToParts(instant);
    const get = (type: Intl.DateTimeFormatPartTypes): string =>
      parts.find((p) => p.type === type)?.value ?? '';
    return new Date(
      `${get('year').padStart(4, '0')}-${get('month')}-${get('day')}T${get('hour')}:${get('minute')}:${get('second')}Z`,
    ).getTime();
  };
  // Offsets on both sides of a transition handle ambiguous and skipped midnights.
  const candidates = [-86_400_000, 0, 86_400_000].map((delta) => {
    const probe = target + delta;
    return target - (localTime(probe) - probe);
  });
  const exact = candidates.filter((instant) => localTime(instant) === target);
  const next = candidates.filter((instant) => localTime(instant) > target);
  const instant = exact.length > 0 ? Math.min(...exact) : Math.min(...next);
  if (!Number.isFinite(instant)) throw new Error('Cannot resolve local midnight');
  return new Date(instant).toISOString().replace('.000Z', 'Z');
}

/** Saved filters stay relative; only the outbound request is rewritten. */
export function resolveRelative(filter: Filter, now: Date, zone: string): Filter {
  if ('and' in filter) return { and: filter.and.map((f) => resolveRelative(f, now, zone)) };
  if ('or' in filter) return { or: filter.or.map((f) => resolveRelative(f, now, zone)) };
  const value = filter.value;
  if (value && !Array.isArray(value) && typeof value === 'object' && 'relative' in value) {
    const type = field(filter.field)?.type;
    if (type === 'date' || type === 'instant') {
      const date = relativeDate(value.relative, now, zone);
      return { ...filter, value: type === 'date' ? date : midnight(date, zone) };
    }
  }
  return filter;
}
