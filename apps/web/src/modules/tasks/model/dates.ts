import type { TaskStatus } from '../types';

/** A calendar date from an instant, independent of the process's time zone. */
export function localDate(now: Date, zone: string): string {
  const parts = new Intl.DateTimeFormat('en-US', {
    timeZone: zone,
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
  }).formatToParts(now);
  const part = (type: Intl.DateTimeFormatPartTypes) =>
    parts.find((p) => p.type === type)?.value ?? '';
  return `${part('year').padStart(4, '0')}-${part('month')}-${part('day')}`;
}
export const DUE_BUCKETS = [
  'overdue',
  'today',
  'this_week',
  'next_week',
  'later',
  'earlier',
] as const;
export type DueBucket = (typeof DUE_BUCKETS)[number];

/** ISO calendar math: UTC holds calendar parts, never the viewer's instant. */
export function addDays(date: string, days: number): string {
  const result = new Date(`${date}T00:00:00Z`);
  result.setUTCDate(result.getUTCDate() + days);
  return result.toISOString().slice(0, 10);
}
export function endOfWeek(date: string): string {
  return addDays(date, (7 - new Date(`${date}T00:00:00Z`).getUTCDay()) % 7);
}
export function dueBucket(
  due: string | null | undefined,
  status: TaskStatus,
  now: Date,
  zone: string,
): DueBucket | null {
  if (!due) return null;
  const today = localDate(now, zone);
  if (due < today) return status === 'done' || status === 'canceled' ? 'earlier' : 'overdue';
  if (due === today) return 'today';
  const end = endOfWeek(today);
  if (due <= end) return 'this_week';
  return due <= addDays(end, 7) ? 'next_week' : 'later';
}
export function isOverdue(
  due: string | null | undefined,
  status: TaskStatus,
  now: Date,
  zone: string,
): boolean {
  return (
    typeof due === 'string' &&
    status !== 'done' &&
    status !== 'canceled' &&
    due < localDate(now, zone)
  );
}
export function dueLabel(due: string | null | undefined, now: Date, zone: string): string {
  if (due === null || due === undefined) return 'No due date';
  const today = localDate(now, zone);
  if (due === today) return 'Today';
  const tomorrow = new Date(`${today}T00:00:00Z`);
  tomorrow.setUTCDate(tomorrow.getUTCDate() + 1);
  if (due === tomorrow.toISOString().slice(0, 10)) return 'Tomorrow';
  return new Intl.DateTimeFormat('en-US', {
    month: 'short',
    day: 'numeric',
    timeZone: 'UTC',
  }).format(new Date(`${due}T00:00:00Z`));
}

/** Mockup fmtDate: calendar due dates stay literal; instants use the viewer's zone. */
export function shortDate(value: string, zone = 'UTC'): string {
  const calendarDate = /^\d{4}-\d{2}-\d{2}$/.test(value);
  return new Intl.DateTimeFormat('en-US', {
    month: 'short',
    day: 'numeric',
    timeZone: calendarDate ? 'UTC' : zone,
  }).format(new Date(calendarDate ? `${value}T00:00:00Z` : value));
}
