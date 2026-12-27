import { diffWordsWithSpace } from 'diff';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { wordDiff, type WordDiffPart } from './word-diff';
import goldenText from './word-diff.golden.json?raw';

const golden = JSON.parse(goldenText) as {
  name: string;
  before: string;
  after: string;
  parts: WordDiffPart[];
}[];

vi.mock('diff', { spy: true });
afterEach(() => vi.clearAllMocks());

describe('wordDiff @SHL-FR-61', () => {
  it.each(golden)('matches the reviewed golden parts: $name', ({ before, after, parts }) => {
    expect(wordDiff(before, after)).toEqual({ kind: 'words', parts });
    expect(
      parts
        .filter((part) => !part.added)
        .map((part) => part.value)
        .join(''),
    ).toBe(before);
    expect(
      parts
        .filter((part) => !part.removed)
        .map((part) => part.value)
        .join(''),
    ).toBe(after);
  });

  it('bounds 2,000 completely rewritten words: the 50 ms timeout aborts to the fallback', () => {
    const before = Array.from({ length: 2000 }, (_, i) => `original${String(i)}`).join(' ');
    const after = Array.from({ length: 2000 }, (_, i) => `rewritten${String(i)}`).join(' ');
    const start = performance.now();
    const result = wordDiff(before, after);
    const elapsed = performance.now() - start;
    console.info(`wordDiff(2,000 rewritten words): ${elapsed.toFixed(2)} ms`);
    expect(result).toEqual({ kind: 'fallback', before, after, reason: 'too_many_changes' });
    expect(diffWordsWithSpace).toHaveBeenCalledWith(before, after, {
      timeout: 50,
      maxEditLength: 2000,
    });
    // The bound is the 50 ms timeout; the margin absorbs tokenizing and a loaded CI runner.
    expect(elapsed).toBeLessThan(300);
  });

  it('skips diffing when the combined input exceeds 60,000 characters', () => {
    const before = 'x'.repeat(61_000);
    expect(wordDiff(before, '')).toEqual({
      kind: 'fallback',
      before,
      after: '',
      reason: 'too_large',
    });
    expect(diffWordsWithSpace).not.toHaveBeenCalled();
    const after = 'y'.repeat(30_001);
    expect(wordDiff('x'.repeat(30_000), after)).toMatchObject({
      kind: 'fallback',
      reason: 'too_large',
    });
    expect(diffWordsWithSpace).not.toHaveBeenCalled();
  });

  it('allows exactly 60,000 characters', () => {
    const before = 'a'.repeat(30_000);
    const after = 'b'.repeat(30_000);
    expect(wordDiff(before, after).kind).toBe('words');
    expect(diffWordsWithSpace).toHaveBeenCalledOnce();
  });

  it.each(['Same text', ''])('returns one unchanged part for identical text (%j)', (text) => {
    expect(wordDiff(text, text)).toEqual({
      kind: 'words',
      parts: [{ value: text, added: false, removed: false }],
    });
  });

  it('reuses recent pairs, distinguishes pair boundaries and evicts the least recently used', () => {
    const first = wordDiff('cache before', 'cache after');
    const second = wordDiff('cache before ', 'cache after');
    expect(wordDiff('cache before', 'cache after')).toBe(first);
    expect(second).not.toBe(first);
    expect(diffWordsWithSpace).toHaveBeenCalledTimes(2);
    for (let i = 0; i < 7; i += 1) wordDiff(`old${String(i)}`, `new${String(i)}`);
    expect(wordDiff('cache before', 'cache after')).toBe(first);
    expect(wordDiff('cache before ', 'cache after')).not.toBe(second);
    expect(diffWordsWithSpace).toHaveBeenCalledTimes(10);
  });
});
