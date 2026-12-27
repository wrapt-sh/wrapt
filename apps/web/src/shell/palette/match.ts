/**
 * The palette's one local match rule (plan 4.8): a case-insensitive word-prefix or substring
 * match, with `[start, end)` highlight ranges in UTF-16 code units. No dependency.
 */

export type Range = readonly [start: number, end: number];

export interface LocalMatch {
  /** Every term starts a word of the text, and the query has at least two characters. */
  strong: boolean;
  /** Highlight ranges in the first text, merged and sorted. */
  ranges: Range[];
}

export function queryTerms(query: string): string[] {
  return query.split(/\s+/u).filter((term) => term !== '');
}

/**
 * Lowercases code point by code point, keeping a code point as it is when its lowercase form has
 * another length (`İ` becomes two code units), so offsets in the result are offsets in `text`.
 */
function fold(text: string): string {
  let out = '';
  for (const char of text) {
    const lower = char.toLowerCase();
    out += lower.length === char.length ? lower : char;
  }
  return out;
}

const WORD_CHAR = /[\p{L}\p{N}]/u;

/** Offsets where a word starts: the start of the text, or after a character that is not a letter or digit. */
function wordStarts(text: string): Set<number> {
  const starts = new Set<number>();
  let previousWord = false;
  let at = 0;
  for (const char of text) {
    const word = WORD_CHAR.test(char);
    if (word && !previousWord) starts.add(at);
    previousWord = word;
    at += char.length;
  }
  return starts;
}

interface TermHit {
  range: Range;
  prefix: boolean;
}

function findTerm(folded: string, starts: Set<number>, term: string): TermHit | null {
  let from = 0;
  let firstAny = -1;
  for (;;) {
    const at = folded.indexOf(term, from);
    if (at < 0) break;
    if (starts.has(at)) return { range: [at, at + term.length], prefix: true };
    if (firstAny < 0) firstAny = at;
    from = at + 1;
  }
  return firstAny < 0 ? null : { range: [firstAny, firstAny + term.length], prefix: false };
}

function merge(ranges: Range[]): Range[] {
  const sorted = [...ranges].sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  const merged: [number, number][] = [];
  for (const [start, end] of sorted) {
    const last = merged[merged.length - 1];
    if (last && start <= last[1]) last[1] = Math.max(last[1], end);
    else merged.push([start, end]);
  }
  return merged;
}

/**
 * Matches `query` against one text or several (title, keywords, ...). Every term must match one
 * of the texts; a term that starts a word counts as a prefix match. The ranges are those in the
 * first text (the one that is displayed). An empty query matches everything with no ranges.
 */
export function matchLocal(texts: string | readonly string[], query: string): LocalMatch | null {
  const list = typeof texts === 'string' ? [texts] : texts;
  const terms = queryTerms(fold(query));
  if (terms.length === 0) return { strong: false, ranges: [] };
  const prepared = list.map((text) => {
    const folded = fold(text);
    return { folded, starts: wordStarts(folded) };
  });

  const ranges: Range[] = [];
  let strong = true;
  for (const term of terms) {
    let best: TermHit | null = null;
    let inFirst = false;
    for (const [index, entry] of prepared.entries()) {
      const found = findTerm(entry.folded, entry.starts, term);
      if (found && (best === null || (found.prefix && !best.prefix))) {
        best = found;
        inFirst = index === 0;
      }
    }
    if (best === null) return null;
    if (!best.prefix) strong = false;
    if (inFirst) ranges.push(best.range);
  }
  const total = terms.join(' ').length;
  return { strong: strong && total >= 2, ranges: merge(ranges) };
}
