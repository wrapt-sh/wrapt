import { describe, expect, it } from 'vitest';
import {
  MAX_CELL_CHARS,
  MAX_ITEM_DATA_CHARS,
  MAX_STROKE_POINTS,
  MAX_TABLE_CHARS,
  cellsError,
  charCount,
  clipChars,
  fitWidths,
  isHttpUrl,
  itemDataSize,
  normalizeCells,
  normalizeTags,
  urlHost,
  validateItemData,
} from './item-data.ts';
import { ITEM_KIND_INFO, ITEM_TYPES, TEXT_TYPES, typeHasText } from './types.ts';
import { validateItem } from './validate.ts';

function grid(rows: number, cols: number, cell: string): string[][] {
  return Array.from({ length: rows }, () => Array.from({ length: cols }, () => cell));
}

describe('ITEM_KIND_INFO', () => {
  it('covers every item type, and only those', () => {
    expect(Object.keys(ITEM_KIND_INFO).sort()).toEqual([...ITEM_TYPES].sort());
  });

  it('gives each kind a label and a non-negative default size', () => {
    for (const type of ITEM_TYPES) {
      const info = ITEM_KIND_INFO[type];
      expect(info.label, type).not.toBe('');
      expect(info.w, type).toBeGreaterThanOrEqual(0);
      expect(info.h, type).toBeGreaterThanOrEqual(0);
      if (type !== 'connector') {
        expect(info.w, type).toBeGreaterThan(0);
        expect(info.interactive, type).toBe(true);
      }
    }
    expect(ITEM_KIND_INFO.connector.resizable).toBe(false);
  });

  it('derives the text kinds from the registry', () => {
    expect([...TEXT_TYPES].sort()).toEqual(['card', 'shape', 'sticky', 'text']);
    for (const type of ITEM_TYPES) expect(typeHasText(type)).toBe(ITEM_KIND_INFO[type].hasText);
  });
});

describe('normalizeTags', () => {
  it('trims, collapses spaces, drops empties and dedupes ignoring case', () => {
    const input = ['  Launch ', 'launch', 'two  words', '', '   ', 'LAUNCH', 'ok'];
    expect(normalizeTags(input)).toEqual(['Launch', 'two words', 'ok']);
  });

  it('cuts each tag to 24 characters and keeps at most 10', () => {
    expect(normalizeTags(['x'.repeat(30)])).toEqual(['x'.repeat(24)]);
    const many = Array.from({ length: 15 }, (_, index) => `tag${index}`);
    expect(normalizeTags(many)).toEqual(many.slice(0, 10));
  });

  it('ignores non-strings and non-arrays', () => {
    expect(normalizeTags([1, null, 'a', {}])).toEqual(['a']);
    expect(normalizeTags('a')).toEqual([]);
    expect(normalizeTags(undefined)).toEqual([]);
  });
});

describe('table cells', () => {
  it('reads ragged and broken values as a rectangle of at least 1 x 1', () => {
    expect(normalizeCells([['a'], ['b', 'c']])).toEqual([
      ['a', ''],
      ['b', 'c'],
    ]);
    expect(normalizeCells([['a', 5], 'x', ['b']])).toEqual([
      ['a', ''],
      ['b', ''],
    ]);
    expect(normalizeCells(undefined)).toEqual([['']]);
    expect(normalizeCells([])).toEqual([['']]);
    expect(normalizeCells([[]])).toEqual([['']]);
  });

  it('reads at most 20 x 20', () => {
    const cells = normalizeCells(grid(25, 30, 'x'));
    expect(cells).toHaveLength(20);
    expect(cells[0]).toHaveLength(20);
  });

  it('accepts a rectangle within the limits', () => {
    expect(cellsError(grid(3, 3, 'a'))).toBeUndefined();
    expect(cellsError(grid(20, 20, 'x'.repeat(20)))).toBeUndefined(); // exactly 8000 characters
  });

  it('refuses ragged, empty, oversized and non-string cells', () => {
    expect(cellsError([['a'], ['b', 'c']])).toMatch(/rectangular/);
    expect(cellsError([])).toBeDefined();
    expect(cellsError([[]])).toBeDefined();
    expect(cellsError(grid(21, 1, ''))).toBeDefined();
    expect(cellsError(grid(1, 21, ''))).toBeDefined();
    expect(cellsError([['a', 1]])).toBeDefined();
    expect(cellsError('x')).toBeDefined();
    expect(cellsError([['x'.repeat(MAX_CELL_CHARS + 1)]])).toBeDefined();
    expect(cellsError([['x'.repeat(MAX_CELL_CHARS)]])).toBeUndefined();
    // 400 cells of 21 characters are 8400 characters in all.
    expect(cellsError(grid(20, 20, 'x'.repeat(21)))).toMatch(String(MAX_TABLE_CHARS));
  });

  it('pads, cuts and clamps widths', () => {
    expect(fitWidths([100, 300], 3, 100)).toEqual([100, 300, 200]);
    expect(fitWidths([100, 300, 50], 2, 100)).toEqual([100, 300]);
    expect(fitWidths([1, 5000], 2, 100)).toEqual([24, 2000]);
    expect(fitWidths(undefined, 2, 100)).toEqual([100, 100]);
    expect(fitWidths(['x', 80], 1, 100)).toEqual([80]);
  });
});

describe('urls', () => {
  it('accepts http and https only, without userinfo or spaces', () => {
    expect(isHttpUrl('https://docs.example/page?a=1#x')).toBe(true);
    expect(isHttpUrl('http://docs.example')).toBe(true);
    expect(isHttpUrl('javascript:alert(1)')).toBe(false);
    expect(isHttpUrl('file:///etc/passwd')).toBe(false);
    expect(isHttpUrl('ftp://docs.example')).toBe(false);
    expect(isHttpUrl('https://user:pw@docs.example')).toBe(false);
    expect(isHttpUrl('https://docs.example/a b')).toBe(false);
    expect(isHttpUrl('https://')).toBe(false);
    expect(isHttpUrl(`https://docs.example/${'a'.repeat(2000)}`)).toBe(false);
    expect(isHttpUrl(5)).toBe(false);
  });

  it('reads the host', () => {
    expect(urlHost('https://docs.example:8443/a?b')).toBe('docs.example:8443');
    expect(urlHost('not a url')).toBe('not a url');
  });
});

describe('validateItemData', () => {
  it('accepts well formed data of each kind and unknown keys', () => {
    const pts = { pts: [0, 0, 5, 5], bw: 5, bh: 5 };
    expect(validateItemData('stroke', { color: 'red', width: 4 }, pts)).toEqual([]);
    const table = { cells: grid(2, 2, 'a'), widths: [10, 20] };
    expect(validateItemData('table', { header: true }, table)).toEqual([]);
    const embed = { url: 'https://docs.example', title: 'T' };
    expect(validateItemData('embed', {}, embed)).toEqual([]);
    const file = { file: 'f1', name: 'a.pdf', size: 3, mime: 'x/y' };
    expect(validateItemData('file', {}, file)).toEqual([]);
    const tagged = { tags: ['a'], future: { any: 1 } };
    expect(validateItemData('sticky', { fill: 'red' }, tagged)).toEqual([]);
    expect(validateItemData('sticky', undefined, undefined)).toEqual([]);
  });

  it('rejects a bad stroke', () => {
    const errors = (s: Record<string, unknown>, d: Record<string, unknown>): string[] =>
      validateItemData('stroke', s, d);
    expect(errors({}, { pts: [0, 0, 1] })).not.toEqual([]);
    expect(errors({}, { pts: [[0, 0]] })).not.toEqual([]);
    expect(errors({}, { pts: [0, Number.NaN] })).not.toEqual([]);
    expect(errors({}, { pts: [0, 0], bw: 0 })).not.toEqual([]);
    expect(errors({ width: 25 }, { pts: [0, 0] })).not.toEqual([]);
    expect(errors({ width: 0.5 }, { pts: [0, 0] })).not.toEqual([]);
  });

  it('allows exactly 1000 points and no more', () => {
    const ok = Array.from({ length: MAX_STROKE_POINTS * 2 }, (_, i) => i % 100);
    expect(validateItemData('stroke', {}, { pts: ok })).toEqual([]);
    expect(validateItemData('stroke', {}, { pts: [...ok, 1, 1] })).not.toEqual([]);
  });

  it('rejects a bad table, embed, file and tags', () => {
    expect(validateItemData('table', {}, { cells: [['a'], ['b', 'c']] })).not.toEqual([]);
    expect(validateItemData('table', {}, { cells: grid(1, 1, 'a'), widths: 'x' })).not.toEqual([]);
    expect(validateItemData('embed', {}, { url: 'javascript:alert(1)' })).not.toEqual([]);
    expect(validateItemData('embed', {}, { url: 'file:///etc/passwd' })).not.toEqual([]);
    expect(validateItemData('embed', {}, { title: 'x'.repeat(201) })).not.toEqual([]);
    expect(validateItemData('embed', {}, { description: 'x'.repeat(501) })).not.toEqual([]);
    expect(validateItemData('embed', {}, { site: 'x'.repeat(101) })).not.toEqual([]);
    expect(validateItemData('file', {}, { size: -1 })).not.toEqual([]);
    expect(validateItemData('file', {}, { name: 5 })).not.toEqual([]);
    expect(validateItemData('sticky', {}, { tags: 'a' })).not.toEqual([]);
    const eleven = Array.from({ length: 11 }, (_, i) => `t${i}`);
    expect(validateItemData('sticky', {}, { tags: eleven })).not.toEqual([]);
    expect(validateItemData('sticky', {}, { tags: ['x'.repeat(25)] })).not.toEqual([]);
    expect(validateItemData('sticky', {}, { tags: [''] })).not.toEqual([]);
  });

  it('caps the serialized style and data at 16,000 characters, escaping counted', () => {
    const fits = { blob: 'x'.repeat(MAX_ITEM_DATA_CHARS - 20) };
    expect(itemDataSize({}, fits)).toBeLessThanOrEqual(MAX_ITEM_DATA_CHARS);
    expect(validateItemData('sticky', {}, fits)).toEqual([]);
    const over = { blob: 'x'.repeat(MAX_ITEM_DATA_CHARS) };
    expect(validateItemData('sticky', {}, over)).not.toEqual([]);
    // Each quote costs two characters once serialized.
    expect(validateItemData('sticky', {}, { blob: '"'.repeat(8100) })).not.toEqual([]);
    // Style counts too.
    const note = { note: 'x'.repeat(MAX_ITEM_DATA_CHARS) };
    expect(validateItemData('sticky', note, {})).not.toEqual([]);
  });

  it('accepts the largest table and the largest stroke within the cap', () => {
    const widths = Array.from({ length: 20 }, () => 160.5);
    const table = { cells: grid(20, 20, 'x'.repeat(20)), widths };
    const look = { fill: 'surface', border: 'line2', header: true };
    expect(validateItemData('table', look, table)).toEqual([]);
    const pts = Array.from({ length: MAX_STROKE_POINTS * 2 }, () => 9999.9);
    const stroke = { pts, bw: 9999.9, bh: 9999.9 };
    expect(validateItemData('stroke', { color: 'ink', width: 24 }, stroke)).toEqual([]);
    expect(itemDataSize({ color: 'ink', width: 24 }, stroke)).toBeLessThan(MAX_ITEM_DATA_CHARS);
  });
});

describe('validateItem with the per-kind rules', () => {
  const base = { id: 'k3f9Xa2LmQ7p', g: [0, 0, 100, 80, 0, null], z: 'a0' };

  it('applies the data rules of the item type', () => {
    const ok = (t: string, d: Record<string, unknown>): boolean =>
      validateItem({ ...base, t, s: {}, d }).ok;
    expect(ok('table', { cells: grid(2, 2, 'a') })).toBe(true);
    expect(ok('table', { cells: [['a'], []] })).toBe(false);
    expect(ok('embed', { url: 'javascript:1' })).toBe(false);
    expect(ok('stroke', { pts: [0, 0, 1, 1] })).toBe(true);
    expect(ok('stroke', { pts: [[0, 0]] })).toBe(false);
  });

  it('refuses an item over the 16,000 character cap', () => {
    const big = { blob: 'x'.repeat(MAX_ITEM_DATA_CHARS) };
    const result = validateItem({ ...base, t: 'sticky', s: {}, d: big });
    expect(result.ok).toBe(false);
    expect(result.errors.join(' ')).toMatch(/16000/);
  });
});

describe('Unicode limits count code points like Rust chars()', () => {
  const emoji = (n: number): string => '\u{1F600}'.repeat(n);

  it('counts and clips by code point', () => {
    expect(charCount(emoji(3))).toBe(3);
    expect(clipChars(emoji(5), 2)).toBe(emoji(2));
    expect(clipChars('abc', 5)).toBe('abc');
  });

  it('accepts a 300-emoji cell and rejects 501', () => {
    expect(cellsError([[emoji(300)]])).toBeUndefined();
    expect(cellsError([[emoji(500)]])).toBeUndefined();
    expect(cellsError([[emoji(501)]])).toBe(`a cell is over ${MAX_CELL_CHARS} characters`);
    expect(validateItemData('table', {}, { cells: [[emoji(300)]] })).toEqual([]);
  });

  it('keeps a 24-emoji tag whole and trims 25 to 24', () => {
    expect(normalizeTags([emoji(24)])).toEqual([emoji(24)]);
    expect(normalizeTags([emoji(25)])).toEqual([emoji(24)]);
    expect(validateItemData('sticky', {}, { tags: [emoji(24)] })).toEqual([]);
    expect(validateItemData('sticky', {}, { tags: [emoji(25)] })).not.toEqual([]);
  });

  it('measures the serialized size in code points', () => {
    expect(itemDataSize({}, { note: emoji(10) })).toBe(itemDataSize({}, { note: 'x'.repeat(10) }));
  });
});
