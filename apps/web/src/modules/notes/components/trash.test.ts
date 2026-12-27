import { describe, expect, it } from 'vitest';
import { daysLeft, TRASH_DAYS } from './trash';

const DAY = 86_400_000;
const NOW = Date.parse('2026-10-24T12:00:00Z');

describe('daysLeft', () => {
  it('counts the 30 days from the trashing', () => {
    expect(daysLeft('2026-10-24T11:00:00Z', NOW)).toBe(TRASH_DAYS);
    expect(daysLeft(new Date(NOW - 3 * DAY).toISOString(), NOW)).toBe(27);
    expect(daysLeft(new Date(NOW - 29.5 * DAY).toISOString(), NOW)).toBe(1);
  });

  it('never goes below zero', () => {
    expect(daysLeft(new Date(NOW - 45 * DAY).toISOString(), NOW)).toBe(0);
  });
});
