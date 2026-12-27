import { diffWordsWithSpace } from 'diff';

export interface WordDiffPart {
  value: string;
  added: boolean;
  removed: boolean;
}

export type WordDiffResult =
  | { kind: 'words'; parts: WordDiffPart[] }
  | { kind: 'fallback'; before: string; after: string; reason: 'too_large' | 'too_many_changes' };

const recent: { before: string; after: string; result: WordDiffResult }[] = [];
const CACHE_SIZE = 8;

/** A bounded, whitespace-aware diff of Markdown source, with a small LRU for repeated renders. */
export function wordDiff(before: string, after: string): WordDiffResult {
  const index = recent.findIndex((entry) => entry.before === before && entry.after === after);
  const cached = recent[index];
  if (cached) {
    recent.splice(index, 1);
    recent.push(cached);
    return cached.result;
  }

  let result: WordDiffResult;
  if (before.length + after.length > 60_000) {
    result = { kind: 'fallback', before, after, reason: 'too_large' };
  } else if (before === after) {
    result = { kind: 'words', parts: [{ value: before, added: false, removed: false }] };
  } else {
    const parts = diffWordsWithSpace(before, after, { timeout: 50, maxEditLength: 2000 });
    result =
      parts === undefined
        ? { kind: 'fallback', before, after, reason: 'too_many_changes' }
        : {
            kind: 'words',
            parts: parts.map((part) => ({
              value: part.value,
              added: part.added,
              removed: part.removed,
            })),
          };
  }
  recent.push({ before, after, result });
  if (recent.length > CACHE_SIZE) recent.shift();
  return result;
}
