import { describe, expect, it } from 'vitest';
import { snoozePresets, wallClockToInstant, withinSnoozeLimit } from './snooze';
const weekdays = [1, 2, 3, 4, 5];
describe('Snooze presets @SHL-FR-54', () => {
  it('adds three hours, skips weekends for Tomorrow and uses next Monday for Next week', () => {
    const presets = snoozePresets(new Date('2026-10-23T12:00:00Z'), 'Europe/Berlin', weekdays);
    expect(presets.map((p) => [p.id, p.label, p.until.toISOString()])).toEqual([
      ['later_today', 'Later today', '2026-10-23T15:00:00.000Z'],
      ['tomorrow', 'Tomorrow', '2026-10-26T08:00:00.000Z'],
      ['next_week', 'Next week', '2026-10-26T08:00:00.000Z'],
    ]);
    expect(presets[1]?.display).toContain('Mon');
    expect(presets[1]?.display).toContain('09:00');
    expect(
      snoozePresets(new Date('2026-10-23T12:00:00Z'), 'Europe/Berlin', [
        ...weekdays,
        6,
      ])[1]?.until.toISOString(),
    ).toBe('2026-10-24T07:00:00.000Z');
    expect(
      snoozePresets(
        new Date('2026-10-26T10:00:00Z'),
        'Europe/Berlin',
        weekdays,
      )[2]?.until.toISOString(),
    ).toBe('2026-11-02T08:00:00.000Z');
  });
  it.each([
    ['Europe/Berlin', '2026-03-27T12:00:00Z', '2026-03-30T07:00:00.000Z'],
    ['Europe/Berlin', '2026-10-23T12:00:00Z', '2026-10-26T08:00:00.000Z'],
    ['America/New_York', '2026-03-06T12:00:00Z', '2026-03-09T13:00:00.000Z'],
    ['America/New_York', '2026-10-30T12:00:00Z', '2026-11-02T14:00:00.000Z'],
  ])('keeps 09:00 across DST in %s at %s', (zone, now, expected) => {
    const presets = snoozePresets(new Date(now), zone, weekdays);
    expect(presets[1]?.until.toISOString()).toBe(expected);
    expect(presets[2]?.until.toISOString()).toBe(expected);
  });
  it('chooses the earlier overlap and moves a gap forward by its size', () => {
    expect(
      wallClockToInstant(
        { year: 2026, month: 10, day: 25, hour: 2, minute: 30 },
        'Europe/Berlin',
      ).toISOString(),
    ).toBe('2026-10-25T00:30:00.000Z');
    expect(
      wallClockToInstant(
        { year: 2026, month: 3, day: 29, hour: 2, minute: 30 },
        'Europe/Berlin',
      ).toISOString(),
    ).toBe('2026-03-29T01:30:00.000Z');
    expect(
      wallClockToInstant(
        { year: 2026, month: 3, day: 8, hour: 2, minute: 30 },
        'America/New_York',
      ).toISOString(),
    ).toBe('2026-03-08T07:30:00.000Z');
  });
  it('refuses invalid workweeks and instants beyond 90 days', () => {
    const now = new Date('2026-10-24T12:00:00Z');
    expect(withinSnoozeLimit(new Date(now.getTime() + 90 * 86400_000), now)).toBe(true);
    expect(withinSnoozeLimit(new Date(now.getTime() + 90 * 86400_000 + 1), now)).toBe(false);
    expect(withinSnoozeLimit(now, now)).toBe(false);
    expect(() => snoozePresets(now, 'UTC', [])).toThrow();
    expect(() => snoozePresets(now, 'UTC', [8])).toThrow();
  });
});
