import { parseTextRef } from '@wrapt/api-client/refs';

/** The index after the `[[ref|label]]` chip at `i`, or -1: its label may hold backticks. */
function skipChip(src: string, i: number): number {
  const end = src.indexOf(']]', i + 2);
  if (end === -1 || !parseTextRef(src.slice(i, end + 2)).ok) return -1;
  return end + 2;
}

/**
 * Finds the first `closer` in `src` at or after `from`, skipping backslash escapes and code spans
 * (a backtick run closed by a run of the same length). Returns -1 when there is none.
 */
export function findClosing(src: string, from: number, closer: string): number {
  let i = from;
  while (i < src.length) {
    const ch = src[i] as string;
    if (ch === '\\') {
      i += 2;
    } else if (ch === '[' && src[i + 1] === '[' && skipChip(src, i) !== -1) {
      i = skipChip(src, i);
    } else if (ch === '`') {
      let run = 1;
      while (src[i + run] === '`') run++;
      const ticks = '`'.repeat(run);
      let j = i + run;
      let close = -1;
      while (j < src.length) {
        const at = src.indexOf(ticks, j);
        if (at === -1) break;
        let end = at + run;
        while (src[end] === '`') end++;
        if (end - at === run) {
          close = end;
          break;
        }
        j = end;
      }
      i = close === -1 ? i + run : close;
    } else if (src.startsWith(closer, i)) {
      return i;
    } else {
      i++;
    }
  }
  return -1;
}
