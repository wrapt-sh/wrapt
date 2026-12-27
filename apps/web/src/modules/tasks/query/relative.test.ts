import { describe, expect, it } from 'vitest';
import { resolveRelative, relativeDate } from './relative';
import type { Filter } from '../types';
describe('relative dates (A5, D7)', () => {
  it('resolves end_of_week to the Sunday on or after the viewer’s today', () => {
    expect(relativeDate('end_of_week', new Date('2026-10-25T12:00:00Z'), 'UTC')).toBe('2026-10-25');
    expect(relativeDate('end_of_week', new Date('2026-10-26T12:00:00Z'), 'UTC')).toBe('2026-11-01');
    expect(
      relativeDate('end_of_week', new Date('2026-10-26T00:30:00Z'), 'America/Los_Angeles'),
    ).toBe('2026-10-25');
  });
  it.each([
    ['Europe/Berlin', '2026-10-23T22:30:00Z', '2026-10-24'],
    ['America/Los_Angeles', '2026-10-24T06:30:00Z', '2026-10-23'],
    ['Pacific/Kiritimati', '2026-10-23T10:30:00Z', '2026-10-24'],
  ])('resolves near midnight in %s', (zone, now, today) => {
    expect(relativeDate('today', new Date(now), zone)).toBe(today);
  });
  it('uses ISO Monday on Monday and Sunday and clamps month/year arithmetic', () => {
    expect(relativeDate('start_of_week', new Date('2026-10-19T12:00:00Z'), 'Europe/Berlin')).toBe(
      '2026-10-19',
    );
    expect(relativeDate('start_of_week', new Date('2026-10-25T12:00:00Z'), 'Europe/Berlin')).toBe(
      '2026-10-19',
    );
    expect(relativeDate('+1m', new Date('2026-01-31T12:00:00Z'), 'UTC')).toBe('2026-02-28');
    expect(relativeDate('+1y', new Date('2028-02-29T12:00:00Z'), 'UTC')).toBe('2029-02-28');
    for (const [expression, date] of [
      ['yesterday', '2026-10-23'],
      ['tomorrow', '2026-10-25'],
      ['start_of_month', '2026-10-01'],
      ['+7d', '2026-10-31'],
      ['-2w', '2026-10-10'],
    ])
      expect(relativeDate(expression ?? '', new Date('2026-10-24T12:00:00Z'), 'UTC')).toBe(date);
    expect(() => relativeDate('+99999y', new Date('2026-10-24T12:00:00Z'), 'UTC')).toThrow();
    expect(() => relativeDate('now', new Date('2026-10-24T12:00:00Z'), 'UTC')).toThrow();
  });
  it('walks nested ASTs and resolves instants to local midnight across DST', () => {
    const filter: Filter = {
      and: [
        { field: 'due', op: 'lt', value: { relative: 'today' } },
        {
          or: [
            { field: 'created_at', op: 'gte', value: { relative: 'today' } },
            { field: 'updated_at', op: 'lt', value: { relative: 'tomorrow' } },
          ],
        },
      ],
    };
    expect(resolveRelative(filter, new Date('2026-10-25T12:00:00Z'), 'Europe/Berlin')).toEqual({
      and: [
        { field: 'due', op: 'lt', value: '2026-10-25' },
        {
          or: [
            { field: 'created_at', op: 'gte', value: '2026-10-24T22:00:00Z' },
            { field: 'updated_at', op: 'lt', value: '2026-10-25T23:00:00Z' },
          ],
        },
      ],
    });
    expect(filter).toHaveProperty('and.0.value.relative', 'today');
    expect(
      resolveRelative(
        { field: 'created_at', op: 'gte', value: { relative: 'today' } },
        new Date('2026-03-08T20:00:00Z'),
        'America/Los_Angeles',
      ),
    ).toHaveProperty('value', '2026-03-08T08:00:00Z');
    expect(
      resolveRelative(
        { field: 'created_at', op: 'gte', value: { relative: 'today' } },
        new Date('2026-10-23T10:30:00Z'),
        'Pacific/Kiritimati',
      ),
    ).toHaveProperty('value', '2026-10-23T10:00:00Z');
  });
});
