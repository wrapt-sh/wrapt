import { describe, expect, it } from 'vitest';
import { createRng } from '../testing/index.ts';
import {
  RankError,
  compareRank,
  generateKeyBetween,
  generateNKeysBetween,
  isValidRank,
  rebalanceTies,
} from './rank.ts';
import { BETWEEN_VECTORS, N_BETWEEN_VECTORS } from './rank-vectors.ts';

describe('generateKeyBetween (golden vectors of fractional-indexing 4.0.0)', () => {
  it('matches every vector exactly', () => {
    for (const [lower, upper, expected] of BETWEEN_VECTORS) {
      expect(generateKeyBetween(lower, upper)).toBe(expected);
      expect(isValidRank(expected)).toBe(true);
    }
  });

  it('matches the n-key vectors', () => {
    for (const [lower, upper, n, expected] of N_BETWEEN_VECTORS) {
      expect(generateNKeysBetween(lower, upper, n).join(' ')).toBe(expected);
    }
    expect(generateNKeysBetween(null, null, 0)).toEqual([]);
  });

  it('swaps reversed bounds like npm', () => {
    expect(generateKeyBetween('a2', 'a1')).toBe(generateKeyBetween('a1', 'a2'));
  });

  it('rejects invalid and equal keys', () => {
    for (const bad of ['', 'a', 'b1', 'a00', 'a!', 'A00000000000000000000000000']) {
      expect(isValidRank(bad)).toBe(false);
      expect(() => generateKeyBetween(bad, null)).toThrow(RankError);
      expect(() => generateKeyBetween(null, bad)).toThrow(RankError);
    }
    expect(() => generateKeyBetween('a0', 'a0')).toThrow(RankError);
  });

  it('handles the integer extremes', () => {
    expect(generateKeyBetween(null, 'A00000000000000000000000000V')).toBe(
      'A00000000000000000000000000G',
    );
    const maximum = 'zzzzzzzzzzzzzzzzzzzzzzzzzzz';
    expect(generateKeyBetween(maximum, null)).toBe(`${maximum}V`);
  });
});

describe('random inserts', () => {
  it('keeps 1,000 seeded inserts strictly ordered and valid', () => {
    const rng = createRng(2026);
    const keys: string[] = [];
    for (let n = 0; n < 1000; n += 1) {
      const position = Math.floor(rng() * (keys.length + 1));
      const lower = keys[position - 1] ?? null;
      const upper = keys[position] ?? null;
      const key = generateKeyBetween(lower, upper);
      expect(isValidRank(key)).toBe(true);
      if (lower !== null) expect(lower < key).toBe(true);
      if (upper !== null) expect(key < upper).toBe(true);
      keys.splice(position, 0, key);
    }
    expect(new Set(keys).size).toBe(1000);
    expect([...keys].sort()).toEqual(keys);
  });

  it('keeps 200 inserts at one spot ordered', () => {
    let upper = 'a1';
    for (let n = 0; n < 200; n += 1) {
      const key = generateKeyBetween('a0', upper);
      expect('a0' < key && key < upper).toBe(true);
      upper = key;
    }
  });

  it('generates n ordered keys inside open and closed intervals', () => {
    for (const [lower, upper] of [
      [null, null],
      ['a0', null],
      [null, 'a0'],
      ['a0', 'a1'],
    ] as const) {
      const keys = generateNKeysBetween(lower, upper, 25);
      expect(keys).toHaveLength(25);
      for (let i = 1; i < keys.length; i += 1)
        expect((keys[i - 1] ?? '') < (keys[i] ?? '')).toBe(true);
      if (lower !== null) expect(lower < (keys[0] ?? '')).toBe(true);
      if (upper !== null) expect((keys[24] ?? '') < upper).toBe(true);
    }
  });
});

describe('compareRank and rebalanceTies', () => {
  it('orders by rank then id', () => {
    const items = [
      { id: 'b', z: 'a1' },
      { id: 'a', z: 'a1' },
      { id: 'c', z: 'a0' },
    ];
    expect(items.sort(compareRank).map((item) => item.id)).toEqual(['c', 'a', 'b']);
    expect(compareRank({ id: 'a', z: 'a0' }, { id: 'a', z: 'a0' })).toBe(0);
  });

  it('gives tied runs fresh distinct keys in (z, id) order, between their neighbours', () => {
    const sorted = [
      { id: 'a', z: 'a0' },
      { id: 'b', z: 'a1' },
      { id: 'c', z: 'a1' },
      { id: 'd', z: 'a1' },
      { id: 'e', z: 'a2' },
      { id: 'f', z: 'a3' },
      { id: 'g', z: 'a3' },
    ];
    const fresh = rebalanceTies(sorted);
    expect([...fresh.keys()].sort()).toEqual(['b', 'c', 'd', 'f', 'g']);
    const bKey = fresh.get('b') ?? '';
    const cKey = fresh.get('c') ?? '';
    const dKey = fresh.get('d') ?? '';
    expect('a0' < bKey && bKey < cKey && cKey < dKey && dKey < 'a2').toBe(true);
    const fKey = fresh.get('f') ?? '';
    const gKey = fresh.get('g') ?? '';
    expect('a2' < fKey && fKey < gKey).toBe(true);
  });

  it('returns nothing when no ranks are tied', () => {
    expect(
      rebalanceTies([
        { id: 'a', z: 'a0' },
        { id: 'b', z: 'a1' },
      ]).size,
    ).toBe(0);
    expect(rebalanceTies([]).size).toBe(0);
  });

  it('re-ranks a tied run at the start and the end of the list', () => {
    const fresh = rebalanceTies([
      { id: 'a', z: 'a0' },
      { id: 'b', z: 'a0' },
    ]);
    expect((fresh.get('a') ?? '') < (fresh.get('b') ?? '')).toBe(true);
  });

  it('gives adjacent tied runs disjoint, increasing keys', () => {
    const sorted = ['Zz', 'a0', 'a0', 'a0', 'a1', 'a1', 'a1', 'a2'].map((z, i) => ({
      id: `i${i}`,
      z,
    }));
    const fresh = rebalanceTies(sorted);
    expect([...fresh.keys()].sort()).toEqual(['i1', 'i2', 'i3', 'i4', 'i5', 'i6']);
    const merged = sorted.map((item) => fresh.get(item.id) ?? item.z);
    expect(new Set(merged).size).toBe(merged.length);
    for (let i = 1; i < merged.length; i += 1) {
      expect((merged[i - 1] ?? '') < (merged[i] ?? '')).toBe(true);
    }
    for (const key of merged) expect(isValidRank(key)).toBe(true);
  });
});
