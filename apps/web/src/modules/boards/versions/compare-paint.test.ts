import { LIGHT_THEME, type BoardItem } from '@wrapt/board-engine';
import { RecordingContext } from '@wrapt/board-engine/testing';
import { describe, expect, it } from 'vitest';
import { boardItem, itemId } from '../canvas/test-support';
import { compareBounds, compareOutlines, OUTLINE_COLOURS, paintCompare } from './compare-paint';
import { diffItems } from './diff';

const sticky = (n: number, x: number, over: Partial<BoardItem> = {}): BoardItem =>
  boardItem({
    t: 'sticky',
    id: itemId(n),
    g: [x, 0, 100, 100, 0, null],
    text: `n${String(n)}`,
    ...over,
  });
const face = () => ({ available: true, title: 'x' });
const box = { maxWidth: 400, maxHeight: 300, ratio: 1 };

describe('the compare picture (BD7c1 B3)', () => {
  const a = [sticky(1, 0), sticky(2, 200), sticky(3, 400)];
  const b = [sticky(1, 0), sticky(2, 210), sticky(4, 600)];
  const diff = diffItems(a, b);

  it('outlines added and changed items from B and removed items from A', () => {
    const outlines = compareOutlines(diff, a, b);
    const byKind = (kind: string) => outlines.filter((o) => o.kind === kind);
    expect(byKind('added').map((o) => o.id)).toEqual([itemId(4)]);
    expect(byKind('changed')).toHaveLength(1);
    expect(byKind('changed')[0]?.rect.x).toBe(210);
    expect(byKind('removed').map((o) => o.id)).toEqual([itemId(3)]);
    expect(byKind('removed')[0]?.rect.x).toBe(400);
  });

  it('bounds hold B and the removed items of A', () => {
    const bounds = compareBounds(b, compareOutlines(diff, a, b));
    expect(bounds).toBeDefined();
    expect(bounds?.x).toBeLessThanOrEqual(0);
    expect((bounds?.x ?? 0) + (bounds?.w ?? 0)).toBeGreaterThanOrEqual(700);
  });

  it('strokes green, amber and dashed red outlines over the painted items', () => {
    const ctx = new RecordingContext();
    const size = paintCompare(ctx, diff, a, b, box, LIGHT_THEME, face);
    expect(size).toBeDefined();
    const strokes = ctx.named('strokeRect');
    const styles = strokes.map((call) => call.state.strokeStyle);
    expect(styles).toContain(OUTLINE_COLOURS.added);
    expect(styles).toContain(OUTLINE_COLOURS.changed);
    expect(styles).toContain(OUTLINE_COLOURS.removed);
    const removed = strokes.find((call) => call.state.strokeStyle === OUTLINE_COLOURS.removed);
    expect(removed?.state.lineDash.length).toBeGreaterThan(0);
    const added = strokes.find((call) => call.state.strokeStyle === OUTLINE_COLOURS.added);
    expect(added?.state.lineDash).toEqual([]);
  });

  it('paints no outline for identical versions and nothing for two empty ones', () => {
    const same = diffItems(a, a);
    const ctx = new RecordingContext();
    expect(paintCompare(ctx, same, a, a, box, LIGHT_THEME, face)).toBeDefined();
    expect(ctx.named('strokeRect')).toEqual([]);
    const empty = new RecordingContext();
    expect(paintCompare(empty, diffItems([], []), [], [], box, LIGHT_THEME, face)).toBeUndefined();
    expect(empty.calls).toEqual([]);
  });

  it('shows an unreadable card as Unavailable in the compare picture', () => {
    const card = boardItem({
      t: 'ref_card',
      id: itemId(9),
      d: { ref: 'T-205', title: 'SecretRoadmap' },
    });
    const ctx = new RecordingContext();
    paintCompare(ctx, diffItems([], [card]), [], [card], box, LIGHT_THEME, () => ({
      available: false,
      title: '',
    }));
    const calls = JSON.stringify(ctx.calls);
    expect(calls).toContain('Unavailable');
    expect(calls).not.toContain('SecretRoadmap');
  });
});
