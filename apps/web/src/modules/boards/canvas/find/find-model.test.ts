import { describe, expect, it } from 'vitest';
import { findLabel, stepIndex } from './find-model';

describe('stepIndex', () => {
  it('wraps around in both directions', () => {
    expect(stepIndex(0, 3, 1)).toBe(1);
    expect(stepIndex(2, 3, 1)).toBe(0);
    expect(stepIndex(0, 3, -1)).toBe(2);
    expect(stepIndex(0, 0, 1)).toBe(0);
  });
});

describe('findLabel', () => {
  it('is empty for no query, "No results" for no hit and "n of m" otherwise', () => {
    expect(findLabel('', 0, 0)).toBe('');
    expect(findLabel('  ', 0, 0)).toBe('');
    expect(findLabel('x', 0, 0)).toBe('No results');
    expect(findLabel('x', 3, 1)).toBe('2 of 3');
  });
});
