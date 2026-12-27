import { describe, expect, it } from 'vitest';
import { createRng } from '../testing/index.ts';
import { ID_ALPHABET, isValidItemId, newItemId } from './ids.ts';

describe('item ids', () => {
  it('generates 12 characters from [A-Za-z0-9_-]', () => {
    const rng = createRng(1);
    for (let n = 0; n < 200; n += 1) {
      const id = newItemId(rng);
      expect(id).toHaveLength(12);
      expect(id).toMatch(/^[A-Za-z0-9_-]{12}$/);
      expect(isValidItemId(id)).toBe(true);
    }
  });

  it('is deterministic for a seed and differs between seeds', () => {
    expect(newItemId(createRng(7))).toBe(newItemId(createRng(7)));
    expect(newItemId(createRng(7))).not.toBe(newItemId(createRng(8)));
  });

  it('uses the whole alphabet', () => {
    const rng = createRng(3);
    const seen = new Set<string>();
    for (let n = 0; n < 400; n += 1) for (const char of newItemId(rng)) seen.add(char);
    expect(seen.size).toBe(ID_ALPHABET.length);
  });

  it('generates valid ids without a seed', () => {
    expect(isValidItemId(newItemId())).toBe(true);
    expect(newItemId()).not.toBe(newItemId());
  });

  it('rejects ids outside the grammar', () => {
    for (const bad of [
      '',
      'short',
      'abcdefghijklm',
      'abcdefghijk!',
      'abcdefghijk ',
      'abcdefghijké',
    ]) {
      expect(isValidItemId(bad)).toBe(false);
    }
    expect(isValidItemId(12)).toBe(false);
    expect(isValidItemId(null)).toBe(false);
    expect(isValidItemId('k3f9Xa2LmQ7p')).toBe(true);
    expect(isValidItemId('_-_-_-_-_-_-')).toBe(true);
  });
});
