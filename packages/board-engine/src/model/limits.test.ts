import { describe, expect, it } from 'vitest';
import { makeItem } from '../testing/index.ts';
import { createBoardDoc } from './doc.ts';
import { addItem } from './items.ts';
import {
  MAX_FRAMES,
  MAX_ITEMS,
  MAX_TEXT_CHARS,
  MAX_UPDATE_BYTES,
  WARN_ITEMS,
  canAddItem,
  canAddWithCounts,
  checkLimits,
  countBoard,
  evaluateLimits,
  isTextWithinLimit,
} from './limits.ts';

describe('limits', () => {
  it('exports the ADR-0101 constants', () => {
    expect(WARN_ITEMS).toBe(10_000);
    expect(MAX_ITEMS).toBe(25_000);
    expect(MAX_TEXT_CHARS).toBe(20_000);
    expect(MAX_FRAMES).toBe(1_000);
    expect(MAX_UPDATE_BYTES).toBe(2 * 1024 * 1024);
  });

  it('warns from 10,000 items and is full at 25,000', () => {
    expect(evaluateLimits({ items: 9_999, frames: 0 }).status).toBe('ok');
    expect(evaluateLimits({ items: 10_000, frames: 0 }).status).toBe('warn');
    expect(evaluateLimits({ items: 24_999, frames: 0 }).status).toBe('warn');
    expect(evaluateLimits({ items: 25_000, frames: 0 })).toMatchObject({
      status: 'full',
      overLimit: false,
    });
    expect(evaluateLimits({ items: 25_001, frames: 0 }).overLimit).toBe(true);
  });

  it('refuses items above 25,000 and warns when the new count reaches 10,000', () => {
    expect(canAddWithCounts({ items: 24_999, frames: 0 }, 'sticky')).toEqual({
      ok: true,
      warn: true,
    });
    expect(canAddWithCounts({ items: 25_000, frames: 0 }, 'sticky')).toEqual({
      ok: false,
      reason: 'items',
      limit: 25_000,
    });
    expect(canAddWithCounts({ items: 9_998, frames: 0 }, 'sticky')).toEqual({
      ok: true,
      warn: false,
    });
    expect(canAddWithCounts({ items: 9_999, frames: 0 }, 'sticky')).toEqual({
      ok: true,
      warn: true,
    });
  });

  it('refuses frames above 1,000 but not other items', () => {
    expect(canAddWithCounts({ items: 1_005, frames: 999 }, 'frame').ok).toBe(true);
    expect(canAddWithCounts({ items: 1_005, frames: 1_000 }, 'frame')).toEqual({
      ok: false,
      reason: 'frames',
      limit: 1_000,
    });
    expect(canAddWithCounts({ items: 1_005, frames: 1_000 }, 'sticky').ok).toBe(true);
  });

  it('limits text to 20,000 characters', () => {
    expect(isTextWithinLimit(0)).toBe(true);
    expect(isTextWithinLimit(20_000)).toBe(true);
    expect(isTextWithinLimit(20_001)).toBe(false);
  });

  it('counts items and frames of a document', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: 'a'.padEnd(12, '_') }));
    addItem(doc, makeItem({ id: 'f'.padEnd(12, '_'), t: 'frame' }));
    expect(countBoard(doc)).toEqual({ items: 2, frames: 1 });
    expect(checkLimits(doc)).toEqual({ items: 2, frames: 1, status: 'ok', overLimit: false });
    expect(canAddItem(doc, 'frame')).toEqual({ ok: true, warn: false });
  });
});
