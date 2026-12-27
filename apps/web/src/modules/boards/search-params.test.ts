import { describe, expect, it } from 'vitest';
import { boardSearchSchema } from './search-params';

describe('the board page search params (BD7a)', () => {
  it('reads the tag filter', () => {
    expect(boardSearchSchema.parse({ tag: 'design,ship' }).tag).toBe('design,ship');
  });

  it('reads no filter when it is missing or not text', () => {
    expect(boardSearchSchema.parse({}).tag).toBeUndefined();
    expect(boardSearchSchema.parse({ tag: 5 }).tag).toBeUndefined();
    expect(boardSearchSchema.parse({ tag: ['a'] }).tag).toBeUndefined();
  });
});
