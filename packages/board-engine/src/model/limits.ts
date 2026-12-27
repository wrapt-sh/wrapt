import type * as Y from 'yjs';
import { getItems } from './doc.ts';
import type { ItemType } from './types.ts';

/** Limits of ADR-0101 section 2 (enforced on the leader; the client uses them to refuse early). */
export const WARN_ITEMS = 10_000;
export const MAX_ITEMS = 25_000;
export const MAX_TEXT_CHARS = 20_000;
export const MAX_FRAMES = 1_000;
export const MAX_UPDATE_BYTES = 2 * 1024 * 1024;

export interface BoardCounts {
  items: number;
  frames: number;
}

export type LimitStatus = 'ok' | 'warn' | 'full';

export interface LimitReport extends BoardCounts {
  /** `warn` from 10,000 items, `full` when no more items can be added. */
  status: LimitStatus;
  /** True when the item count is above the hard limit. */
  overLimit: boolean;
}

export type AddCheck =
  { ok: true; warn: boolean } | { ok: false; reason: 'items' | 'frames'; limit: number };

export function countBoard(doc: Y.Doc): BoardCounts {
  let frames = 0;
  const items = getItems(doc);
  items.forEach((item) => {
    if (item.get('t') === 'frame') frames += 1;
  });
  return { items: items.size, frames };
}

export function evaluateLimits(counts: BoardCounts): LimitReport {
  const status: LimitStatus =
    counts.items >= MAX_ITEMS ? 'full' : counts.items >= WARN_ITEMS ? 'warn' : 'ok';
  return { ...counts, status, overLimit: counts.items > MAX_ITEMS };
}

export function checkLimits(doc: Y.Doc): LimitReport {
  return evaluateLimits(countBoard(doc));
}

/** Whether one more item of `type` fits: items are refused above 25,000 and frames above 1,000. */
export function canAddWithCounts(counts: BoardCounts, type: ItemType): AddCheck {
  if (counts.items + 1 > MAX_ITEMS) return { ok: false, reason: 'items', limit: MAX_ITEMS };
  if (type === 'frame' && counts.frames + 1 > MAX_FRAMES) {
    return { ok: false, reason: 'frames', limit: MAX_FRAMES };
  }
  return { ok: true, warn: counts.items + 1 >= WARN_ITEMS };
}

export function canAddItem(doc: Y.Doc, type: ItemType): AddCheck {
  return canAddWithCounts(countBoard(doc), type);
}

/** Whether a text of `length` characters is within the per-item limit. */
export function isTextWithinLimit(length: number): boolean {
  return length <= MAX_TEXT_CHARS;
}
