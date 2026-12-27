import { describe, expect, it } from 'vitest';
import { dueBucket, dueLabel, isOverdue, localDate, shortDate } from './dates';
describe('due dates in the viewer’s zone (A4, D7)', () => {
  const now = new Date('2026-10-24T00:30:00Z');
  it('uses the viewer’s calendar day near midnight', () => {
    expect(localDate(now, 'Europe/Berlin')).toBe('2026-10-24');
    expect(localDate(now, 'America/Los_Angeles')).toBe('2026-10-23');
    expect(localDate(now, 'Pacific/Kiritimati')).toBe('2026-10-24');
    expect(isOverdue('2026-10-23', 'todo', now, 'Europe/Berlin')).toBe(true);
    expect(isOverdue('2026-10-23', 'todo', now, 'America/Los_Angeles')).toBe(false);
    for (const status of ['done', 'canceled'] as const)
      expect(isOverdue('2026-10-01', status, now, 'Europe/Berlin')).toBe(false);
    expect(isOverdue(null, 'todo', now, 'Europe/Berlin')).toBe(false);
    expect(isOverdue(undefined, 'todo', now, 'Europe/Berlin')).toBe(false);
  });
  it('prints Today, Tomorrow and a calendar date without depending on the process zone', () => {
    expect(dueLabel('2026-10-24', now, 'Europe/Berlin')).toBe('Today');
    expect(dueLabel('2026-10-25', now, 'Europe/Berlin')).toBe('Tomorrow');
    expect(dueLabel('2026-10-30', now, 'Europe/Berlin')).toBe('Oct 30');
    expect(dueLabel(null, now, 'Europe/Berlin')).toBe('No due date');
    expect(dueLabel(undefined, now, 'Europe/Berlin')).toBe('No due date');
  });

  it('prints compact row dates without relative labels and keeps literal due dates across zones', () => {
    expect(shortDate('2026-10-24', 'America/Los_Angeles')).toBe('Oct 24');
    expect(shortDate('2026-10-25', 'Pacific/Kiritimati')).toBe('Oct 25');
    expect(shortDate('2026-10-24T00:30:00Z', 'America/Los_Angeles')).toBe('Oct 23');
    expect(shortDate('2026-10-24T00:30:00Z', 'Europe/Belgrade')).toBe('Oct 24');
  });
});

describe('due buckets (WK1c D5)', () => {
  it.each([
    ['2026-10-25T12:00:00Z', '2026-10-25', 'today'],
    ['2026-10-25T12:00:00Z', '2026-10-26', 'next_week'],
    ['2026-10-25T12:00:00Z', '2026-11-01', 'next_week'],
    ['2026-10-25T12:00:00Z', '2026-11-02', 'later'],
    ['2026-10-26T12:00:00Z', '2026-10-27', 'this_week'],
    ['2026-10-26T12:00:00Z', '2026-11-01', 'this_week'],
    ['2026-10-26T12:00:00Z', '2026-11-02', 'next_week'],
    ['2026-10-26T12:00:00Z', '2026-11-08', 'next_week'],
    ['2026-10-26T12:00:00Z', '2026-11-09', 'later'],
  ])('at %s groups %s as %s across Sunday/Monday', (instant, due, bucket) => {
    expect(dueBucket(due, 'todo', new Date(instant), 'UTC')).toBe(bucket);
  });
  it('uses the profile date, keeps closed past tasks in earlier, and null dates last', () => {
    const now = new Date('2026-10-24T10:30:00Z');
    expect(dueBucket('2026-10-24', 'todo', now, 'Pacific/Kiritimati')).toBe('overdue');
    expect(dueBucket('2026-10-24', 'todo', now, 'Pacific/Pago_Pago')).toBe('this_week');
    for (const status of ['done', 'canceled'] as const) {
      expect(dueBucket('2026-10-24', status, now, 'Pacific/Kiritimati')).toBe('earlier');
      expect(dueBucket('2026-10-25', status, now, 'Pacific/Kiritimati')).toBe('today');
    }
    expect(dueBucket(null, 'todo', now, 'UTC')).toBeNull();
    expect(dueBucket(undefined, 'todo', now, 'UTC')).toBeNull();
  });
});
