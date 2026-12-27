import { describe, expect, it } from 'vitest';
import { fitPreview, THUMB_H, THUMB_W } from './thumb-model';
import type { TemplatePreview } from './types';

const PREVIEW: TemplatePreview = {
  x: 100,
  y: 50,
  width: 400,
  height: 200,
  shapes: [
    { t: 'frame', x: 100, y: 50, w: 400, h: 200, color: null },
    { t: 'sticky', x: 120, y: 70, w: 140, h: 140, color: 'yellow' },
    { t: 'shape', x: 300, y: 100, w: 1, h: 1, color: null },
  ],
};

describe('thumbnail fit (BD3 T2)', () => {
  it('fits the shapes inside the 160x100 box, centred', () => {
    const [frame] = fitPreview(PREVIEW);
    expect(frame?.frame).toBe(true);
    expect(frame?.x).toBeGreaterThanOrEqual(0);
    expect(frame?.y).toBeGreaterThanOrEqual(0);
    expect((frame?.x ?? 0) + (frame?.w ?? 0)).toBeLessThanOrEqual(THUMB_W);
    expect((frame?.y ?? 0) + (frame?.h ?? 0)).toBeLessThanOrEqual(THUMB_H);
    // Centred: the margins on both sides are equal.
    const left = frame?.x ?? 0;
    const right = THUMB_W - left - (frame?.w ?? 0);
    expect(left).toBeCloseTo(right, 5);
  });

  it('gives a sticky its colour from the engine palette and keeps tiny shapes visible', () => {
    const [, sticky, tiny] = fitPreview(PREVIEW);
    expect(sticky?.fill).toBe('#f6cf40');
    expect(tiny?.w).toBe(3);
    expect(tiny?.h).toBe(3);
    expect(tiny?.fill).toBeUndefined();
  });

  it('keeps the order and gives each shape its own key', () => {
    const cells = fitPreview(PREVIEW);
    expect(cells.map((c) => c.frame)).toEqual([true, false, false]);
    expect(new Set(cells.map((c) => c.key)).size).toBe(3);
  });
});
