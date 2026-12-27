import { describe, expect, it } from 'vitest';
import { matchLocal, queryTerms } from './match';

describe('queryTerms', () => {
  it('splits on whitespace and drops empty terms', () => {
    expect(queryTerms('  pricing   page ')).toEqual(['pricing', 'page']);
    expect(queryTerms('   ')).toEqual([]);
  });
});

describe('local match rule', () => {
  it('matches a word prefix, case-insensitively, with UTF-16 ranges', () => {
    const result = matchLocal('Go to Inbox', 'in');
    expect(result).toEqual({ strong: true, ranges: [[6, 8]] });
  });

  it('matches a substring that is not a word start, but not strongly', () => {
    const result = matchLocal('Weekly digest', 'ekl');
    expect(result).toEqual({ strong: false, ranges: [[2, 5]] });
  });

  it('needs every term to match; ranges cover each term', () => {
    expect(matchLocal('Switch theme', 'sw th')).toEqual({
      strong: true,
      ranges: [
        [0, 2],
        [7, 9],
      ],
    });
    expect(matchLocal('Switch theme', 'sw zz')).toBeNull();
  });

  it('returns null when nothing matches and an empty match for an empty query', () => {
    expect(matchLocal('Settings', 'xyz')).toBeNull();
    expect(matchLocal('Settings', '')).toEqual({ strong: false, ranges: [] });
  });

  it('is strong only from two characters of query', () => {
    expect(matchLocal('Settings', 's')?.strong).toBe(false);
    expect(matchLocal('Settings', 'se')?.strong).toBe(true);
  });

  it('prefers a word-prefix hit over an earlier substring hit', () => {
    // "ate" is inside "Create" first, but starts the word "Ate".
    expect(matchLocal('Create Ate', 'ate')).toEqual({ strong: true, ranges: [[7, 10]] });
  });

  it('keeps UTF-16 offsets after astral characters and for characters that change length when lowered', () => {
    expect(matchLocal('🚀 Rocket launch', 'roc')).toEqual({ strong: true, ranges: [[3, 6]] });
    // "İ" lowercases to two code units; the ranges must still index the original text.
    expect(matchLocal('İstanbul trip', 'trip')).toEqual({ strong: true, ranges: [[9, 13]] });
  });

  it('matches across several candidate texts and reports ranges for the first', () => {
    const result = matchLocal(['Assign to…', 'delegate owner'], 'own');
    expect(result).toEqual({ strong: true, ranges: [] });
  });
});
