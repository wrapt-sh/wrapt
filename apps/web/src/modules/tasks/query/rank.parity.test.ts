import { readFileSync } from 'node:fs';
import { generateKeyBetween, generateNKeysBetween } from 'fractional-indexing';
import { describe, expect, it } from 'vitest';

interface RankVectors {
  source: string;
  between: [string | null, string | null, string][];
  n_between: [string | null, string | null, number, string[]][];
  errors: {
    fn: 'between' | 'n_between';
    a: string | null;
    b: string | null;
    n?: number;
    error: string;
  }[];
}

// Keep the path out of Vite's static new-URL asset rewriting: node:fs reads the committed file.
const fixture = '../../../../../../crates/platform/core/tests/fixtures/rank_vectors.json';
const vectors = JSON.parse(readFileSync(new URL(fixture, import.meta.url), 'utf8')) as RankVectors;

describe('WK1a rank parity (H2, fractional-indexing 4.0.0)', () => {
  it('uses the server vectors for the default alphabet', () => {
    expect(vectors.source).toBe('fractional-indexing 4.0.0 (npm, CC0-1.0), default alphabet');
    expect(vectors.between.length).toBeGreaterThan(0);
    expect(vectors.n_between.length).toBeGreaterThan(0);
    expect(vectors.errors.length).toBeGreaterThan(0);
  });

  it.each(vectors.between)('between(%j, %j) = %s', (a, b, expected) => {
    expect(generateKeyBetween(a, b)).toBe(expected);
  });

  it.each(vectors.n_between)('n_between(%j, %j, %i)', (a, b, n, expected) => {
    expect(generateNKeysBetween(a, b, n)).toEqual(expected);
  });

  it.each(vectors.errors)('rejects $fn($a, $b)', (vector) => {
    expect(() => {
      if (vector.fn === 'between') generateKeyBetween(vector.a, vector.b);
      else {
        if (vector.n === undefined) throw new Error('Missing n_between vector count');
        generateNKeysBetween(vector.a, vector.b, vector.n);
      }
    }).toThrow(vector.error);
  });
});
