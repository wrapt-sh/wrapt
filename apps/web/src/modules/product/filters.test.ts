import { describe, expect, it } from 'vitest';
import { filterLabel, filtersOf, parseFilter, toFilterText } from './filters';

describe('Metrics filters in the URL (DT6b I5b, PA-FR-26)', () => {
  it('writes and reads a filter as field, operator and value', () => {
    expect(toFilterText({ field: 'account.plan', op: 'eq', value: 'team' })).toBe(
      'account.plan:eq:team',
    );
    expect(parseFilter('account.plan:eq:team')).toEqual({
      field: 'account.plan',
      op: 'eq',
      value: 'team',
    });
    // A colon inside the value stays in the value.
    expect(parseFilter('properties.url:contains:https://a.example')).toEqual({
      field: 'properties.url',
      op: 'contains',
      value: 'https://a.example',
    });
  });

  it('reads a list for in and not_in, and no value for is_set', () => {
    expect(parseFilter('country:in:DE,FR')).toEqual({
      field: 'country',
      op: 'in',
      value: ['DE', 'FR'],
    });
    expect(parseFilter('country:is_set')).toEqual({ field: 'country', op: 'is_set' });
    expect(toFilterText({ field: 'country', op: 'not_in', value: ['DE', 'FR'] })).toBe(
      'country:not_in:DE,FR',
    );
  });

  it('refuses text that is not a filter', () => {
    expect(parseFilter('country')).toBeUndefined();
    expect(parseFilter('country:like:x')).toBeUndefined();
    expect(parseFilter('country:eq')).toBeUndefined();
    expect(parseFilter(':eq:x')).toBeUndefined();
  });

  it('keeps the valid ones, at most five', () => {
    expect(filtersOf(undefined)).toEqual([]);
    expect(filtersOf(['a:eq:1', 'bad', 'b:neq:2'])).toEqual([
      { field: 'a', op: 'eq', value: '1' },
      { field: 'b', op: 'neq', value: '2' },
    ]);
    expect(filtersOf(['a:eq:1', 'b:eq:1', 'c:eq:1', 'd:eq:1', 'e:eq:1', 'f:eq:1'])).toHaveLength(5);
  });

  it('labels a filter in words', () => {
    expect(filterLabel({ field: 'account.plan', op: 'eq', value: 'team' })).toBe(
      'account.plan is team',
    );
    expect(filterLabel({ field: 'country', op: 'in', value: ['DE', 'FR'] })).toBe(
      'country is one of DE, FR',
    );
    expect(filterLabel({ field: 'country', op: 'is_not_set' })).toBe('country is not set');
  });
});
