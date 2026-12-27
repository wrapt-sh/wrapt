import type { ItemType } from './types.ts';

/*
 * Per-kind data conventions of the V1 item kinds (plan 2026-11-01-boards-v1-items, design
 * decision 1) and the one shared limit that keeps every item readable by agents (ADR-0103 caps a
 * read at 24,000 characters). Engine commands, `validateItem` and the Rust agent validator all
 * apply the same numbers.
 *
 *   stroke  d.pts  flat [x0,y0,x1,y1,...] in a base space of size d.bw x d.bh, at most 1000 points
 *   table   d.cells  rows of strings (1-20 x 1-20, a cell at most 500 chars, 8000 in all);
 *           d.widths  optional relative column weights (the painter scales them to the item)
 *   embed   d.url (http or https, 2000), d.title (200), d.description (500), d.site (100)
 *   any     d.tags  at most 10 strings of at most 24 chars
 *   any     d plus s serialize to at most 16,000 characters
 */

/** The cap on the serialized `d` plus `s` of one item. */
export const MAX_ITEM_DATA_CHARS = 16_000;
export const MAX_STROKE_POINTS = 1000;
export const MIN_STROKE_WIDTH = 1;
export const MAX_STROKE_WIDTH = 24;
export const MAX_TABLE_DIM = 20;
export const MAX_CELL_CHARS = 500;
export const MAX_TABLE_CHARS = 8000;
/** Relative column width used when a table has no (usable) `d.widths`. */
export const DEFAULT_COL_WIDTH = 100;
export const MIN_COL_WIDTH = 24;
export const MAX_COL_WIDTH = 2000;
export const MAX_TAGS = 10;
export const MAX_TAG_CHARS = 24;
export const MAX_URL_CHARS = 2000;
export const MAX_TITLE_CHARS = 200;
export const MAX_DESCRIPTION_CHARS = 500;
export const MAX_SITE_CHARS = 100;
export const MAX_FILE_NAME_CHARS = 255;

function isNum(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value);
}

/**
 * The length of a text in Unicode code points, the way Rust's `chars().count()` counts (a
 * character outside the BMP, such as an emoji, is one, not two UTF-16 units).
 */
export function charCount(text: string): number {
  return Array.from(text).length;
}

/** The first `limit` code points of a text (never cuts a surrogate pair in half). */
export function clipChars(text: string, limit: number): string {
  return text.length <= limit ? text : Array.from(text).slice(0, limit).join('');
}

/** The length of a value's JSON text in code points (0 when it has none). */
export function serializedSize(value: unknown): number {
  const json = JSON.stringify(value) as string | undefined;
  return json === undefined ? 0 : charCount(json);
}

/** Characters of the serialized style and data of an item (escaping included). */
export function itemDataSize(s: unknown, d: unknown): number {
  return serializedSize(s) + serializedSize(d);
}

export function isItemDataWithinLimit(s: unknown, d: unknown): boolean {
  return itemDataSize(s, d) <= MAX_ITEM_DATA_CHARS;
}

// ---------------------------------------------------------------- tags

/**
 * Cleans a tag list for writing: trimmed, inner whitespace collapsed, empty ones dropped, each cut
 * to 24 characters, duplicates (ignoring case) removed keeping the first, at most 10 kept.
 */
export function normalizeTags(input: unknown): string[] {
  if (!Array.isArray(input)) return [];
  const seen = new Set<string>();
  const tags: string[] = [];
  for (const entry of input as unknown[]) {
    if (typeof entry !== 'string') continue;
    const collapsed = entry.replace(/\s+/g, ' ').trim();
    const tag = clipChars(collapsed, MAX_TAG_CHARS).trim();
    const key = tag.toLowerCase();
    if (tag === '' || seen.has(key)) continue;
    seen.add(key);
    tags.push(tag);
    if (tags.length >= MAX_TAGS) break;
  }
  return tags;
}

/** The tags of an item's data, normalised (an unusable value reads as no tags). */
export function readTags(d: Record<string, unknown>): string[] {
  return normalizeTags(d['tags']);
}

// ---------------------------------------------------------------- urls

const HTTP_URL = /^https?:\/\/[^\s/?#@]+(?:[/?#]\S*)?$/i;

/** Whether the text is an http or https URL (no userinfo, no spaces) of at most 2000 chars. */
export function isHttpUrl(value: unknown): value is string {
  return typeof value === 'string' && charCount(value) <= MAX_URL_CHARS && HTTP_URL.test(value);
}

/** The host of an http(s) URL for a card that has no title; the text itself when not a URL. */
export function urlHost(url: string): string {
  const match = /^https?:\/\/([^\s/?#@]+)/i.exec(url);
  return match?.[1] ?? url;
}

// ---------------------------------------------------------------- table

/**
 * Reads `d.cells` into a rectangular array of strings: rows are padded with empty cells to the
 * widest row, a non-string cell reads as empty, and the result is at least 1 x 1 and at most
 * 20 x 20 (a longer document is read as its top-left corner). Never throws.
 */
export function normalizeCells(value: unknown): string[][] {
  const rows: unknown[][] = Array.isArray(value)
    ? (value as unknown[]).filter((row): row is unknown[] => Array.isArray(row))
    : [];
  const kept = rows.slice(0, MAX_TABLE_DIM);
  const cols = Math.min(
    MAX_TABLE_DIM,
    kept.reduce((widest, row) => Math.max(widest, row.length), 0),
  );
  if (kept.length === 0 || cols === 0) return [['']];
  return kept.map((row) =>
    Array.from({ length: cols }, (_, col) => {
      const cell = row[col];
      return typeof cell === 'string' ? cell : '';
    }),
  );
}

/** Characters in all cells together. */
export function cellChars(cells: readonly (readonly string[])[]): number {
  return cells.reduce(
    (sum, row) => sum + row.reduce((inner, cell) => inner + charCount(cell), 0),
    0,
  );
}

/** Why a cells value is not acceptable, or undefined when it is. */
export function cellsError(value: unknown): string | undefined {
  if (!Array.isArray(value)) return 'd.cells must be an array of rows';
  const rows = value as unknown[];
  if (rows.length < 1 || rows.length > MAX_TABLE_DIM) {
    return `d.cells must have 1 to ${MAX_TABLE_DIM} rows`;
  }
  let cols = -1;
  let total = 0;
  for (const row of rows) {
    if (!Array.isArray(row)) return 'd.cells rows must be arrays';
    const cells = row as unknown[];
    if (cells.length < 1 || cells.length > MAX_TABLE_DIM) {
      return `d.cells rows must have 1 to ${MAX_TABLE_DIM} cells`;
    }
    if (cols === -1) cols = cells.length;
    else if (cols !== cells.length) return 'd.cells must be rectangular';
    for (const cell of cells) {
      if (typeof cell !== 'string') return 'd.cells cells must be strings';
      const size = charCount(cell);
      if (size > MAX_CELL_CHARS) return `a cell is over ${MAX_CELL_CHARS} characters`;
      total += size;
    }
  }
  if (total > MAX_TABLE_CHARS) return `cells are over ${MAX_TABLE_CHARS} characters in all`;
  return undefined;
}

/** Column widths clamped to 24..2000, padded or cut to `cols` (padding repeats the mean width). */
export function fitWidths(widths: unknown, cols: number, fallback: number): number[] {
  const clamp = (w: number): number => Math.min(MAX_COL_WIDTH, Math.max(MIN_COL_WIDTH, w));
  const given = Array.isArray(widths) ? (widths as unknown[]).filter(isNum).map(clamp) : [];
  const mean = given.length === 0 ? fallback : given.reduce((sum, w) => sum + w, 0) / given.length;
  return Array.from({ length: cols }, (_, col) => given[col] ?? mean);
}

// ---------------------------------------------------------------- validation

function textFieldErrors(
  d: Record<string, unknown>,
  limits: Record<string, number>,
  errors: string[],
): void {
  for (const [key, limit] of Object.entries(limits)) {
    const value = d[key];
    if (value === undefined) continue;
    if (typeof value !== 'string') errors.push(`d.${key} must be a string`);
    else if (charCount(value) > limit) errors.push(`d.${key} is over ${limit} characters`);
  }
}

function strokeErrors(
  s: Record<string, unknown>,
  d: Record<string, unknown>,
  errors: string[],
): void {
  const pts = d['pts'];
  if (pts !== undefined) {
    if (!Array.isArray(pts)) {
      errors.push('d.pts must be a flat array of numbers');
    } else {
      const list = pts as unknown[];
      if (list.length % 2 !== 0) errors.push('d.pts must hold x and y pairs');
      if (list.length > MAX_STROKE_POINTS * 2) {
        errors.push(`d.pts has more than ${MAX_STROKE_POINTS} points`);
      } else if (!list.every(isNum)) {
        errors.push('d.pts must hold finite numbers');
      }
    }
  }
  for (const key of ['bw', 'bh']) {
    const value = d[key];
    if (value !== undefined && (!isNum(value) || value <= 0)) {
      errors.push(`d.${key} must be a number above 0`);
    }
  }
  const width = s['width'];
  const badWidth = !isNum(width) || width < MIN_STROKE_WIDTH || width > MAX_STROKE_WIDTH;
  if (width !== undefined && badWidth) {
    errors.push(`s.width must be ${MIN_STROKE_WIDTH} to ${MAX_STROKE_WIDTH}`);
  }
}

function tableErrors(d: Record<string, unknown>, errors: string[]): void {
  if (d['cells'] !== undefined) {
    const problem = cellsError(d['cells']);
    if (problem) errors.push(problem);
  }
  const widths = d['widths'];
  if (widths !== undefined) {
    const list = Array.isArray(widths) ? (widths as unknown[]) : undefined;
    if (!list || list.length > MAX_TABLE_DIM || !list.every(isNum)) {
      errors.push('d.widths must be up to 20 numbers');
    }
  }
}

function embedErrors(d: Record<string, unknown>, errors: string[]): void {
  const url = d['url'];
  if (url !== undefined && url !== '' && !isHttpUrl(url)) {
    errors.push('d.url must be an http or https URL of at most 2000 characters');
  }
  textFieldErrors(
    d,
    { title: MAX_TITLE_CHARS, description: MAX_DESCRIPTION_CHARS, site: MAX_SITE_CHARS },
    errors,
  );
}

function fileErrors(d: Record<string, unknown>, errors: string[]): void {
  textFieldErrors(d, { file: 200, name: MAX_FILE_NAME_CHARS, mime: 200 }, errors);
  const size = d['size'];
  if (size !== undefined && (!isNum(size) || size < 0)) errors.push('d.size must be 0 or more');
}

function tagErrors(d: Record<string, unknown>, errors: string[]): void {
  const tags = d['tags'];
  if (tags === undefined) return;
  if (!Array.isArray(tags)) {
    errors.push('d.tags must be an array of strings');
    return;
  }
  const list = tags as unknown[];
  if (list.length > MAX_TAGS) errors.push(`d.tags has more than ${MAX_TAGS} tags`);
  for (const tag of list) {
    if (typeof tag !== 'string' || tag.trim() === '' || charCount(tag) > MAX_TAG_CHARS) {
      errors.push(`a tag must be 1 to ${MAX_TAG_CHARS} characters`);
      break;
    }
  }
}

/**
 * The errors of an item's style and data under the V1 conventions: the keys of the kind that are
 * present must be well formed (other keys are left alone), tags are checked for every kind, and
 * the serialized `s` plus `d` must fit the 16,000 character item cap. Empty list: acceptable.
 */
export function validateItemData(
  type: ItemType,
  s: Record<string, unknown> | undefined,
  d: Record<string, unknown> | undefined,
): string[] {
  const style = s ?? {};
  const data = d ?? {};
  const errors: string[] = [];
  switch (type) {
    case 'stroke':
      strokeErrors(style, data, errors);
      break;
    case 'table':
      tableErrors(data, errors);
      break;
    case 'embed':
      embedErrors(data, errors);
      break;
    case 'file':
      fileErrors(data, errors);
      break;
    default:
      break;
  }
  tagErrors(data, errors);
  const size = itemDataSize(style, data);
  if (size > MAX_ITEM_DATA_CHARS) {
    errors.push(`style and data are ${size} characters, over the ${MAX_ITEM_DATA_CHARS} limit`);
  }
  return errors;
}
