import { useOptimisticPatch } from '@/shell/sdk';
import { patchNote } from './requests';
import type { Note } from './types';

/**
 * Title and icon edits (WK2b D5): a merge patch without `If-Match` through the SDK's optimistic
 * patch, so the new value shows at once everywhere the page is cached and a refusal rolls it back
 * with the server's detail in a toast. People's last write wins per field (ADR-0021 section 3).
 */
export function usePatchNote(ref: string) {
  return useOptimisticPatch<Note>(ref, {
    module: 'notes',
    collection: 'notes',
    patch: (body, context) => patchNote(ref, body, context.idempotencyKey),
  });
}

export const TITLE_MAX = 255;

/** A title is 1 to 255 characters after trimming. */
export const isValidTitle = (title: string): boolean =>
  title.trim().length >= 1 && title.length <= TITLE_MAX;

const graphemes = new Intl.Segmenter(undefined, { granularity: 'grapheme' });

/** The first grapheme of the text, so a pasted word becomes one character. */
export function firstGrapheme(text: string): string {
  for (const part of graphemes.segment(text)) return part.segment;
  return '';
}

/** The number of grapheme clusters in the text. */
export function graphemeCount(text: string): number {
  return [...graphemes.segment(text)].length;
}
