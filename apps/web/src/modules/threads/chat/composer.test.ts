import { describe, expect, it } from 'vitest';
import { refsOf } from './Composer';

describe('composer helpers', () => {
  it('collects each [[REF]] token once, in order', () => {
    expect(refsOf('a [[T-205]] b [[T-205]] [[M-40]]')).toEqual(['T-205', 'M-40']);
  });

  it('leaves out brackets that are not entity keys, such as pasted code (the server refuses them)', () => {
    expect(refsOf('df[["col"]] and [[T-205]] and [[a b]] and [[x.y]]')).toEqual(['T-205']);
  });
});
