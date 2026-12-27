import { describe, expect, it } from 'vitest';
import { safeSortForOrder, sortForOrder } from './order';

describe('order (D6, D16)', () => {
  it('falls back to the default order for an unknown field, which the URL schema lets through', () => {
    expect(() => sortForOrder('bogus')).toThrow('Invalid task ordering');
    expect(safeSortForOrder('bogus')).toEqual(sortForOrder('priority'));
    expect(safeSortForOrder('-due,title')).toEqual([
      { field: 'due', dir: 'desc' },
      { field: 'title', dir: 'asc' },
    ]);
  });
});
