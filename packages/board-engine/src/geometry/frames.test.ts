import { describe, expect, it } from 'vitest';
import type { FrameItem } from './frames.ts';
import {
  frameAtPoint,
  frameForItem,
  frameForRect,
  frameMembers,
  frameOutline,
  membersByFrame,
  presentedFrames,
} from './frames.ts';

function item(
  id: string,
  t: FrameItem['t'],
  g: FrameItem['g'],
  z: string,
  pr: string | null = null,
): FrameItem {
  return { id, t, g, z, pr };
}

const items: FrameItem[] = [
  item('frameA', 'frame', [0, 0, 400, 300, 0, null], 'a0', 'a1'),
  item('frameB', 'frame', [300, 0, 400, 300, 0, null], 'a1', 'a0'),
  item('frameC', 'frame', [1000, 0, 200, 200, 0, null], 'a2'),
  item('childA', 'sticky', [10, 10, 100, 100, 0, 'frameA'], 'a3'),
  item('childB', 'sticky', [20, 20, 50, 50, 0, 'frameA'], 'a2'),
  item('loose', 'sticky', [350, 50, 100, 100, 0, null], 'a4'),
  item('far', 'sticky', [2000, 2000, 10, 10, 0, null], 'a5'),
];

describe('frame membership', () => {
  it('finds the frame at a point, the highest rank winning in an overlap', () => {
    expect(frameAtPoint(items, { x: 100, y: 100 })).toBe('frameA');
    expect(frameAtPoint(items, { x: 500, y: 100 })).toBe('frameB');
    // x 300..400 is covered by both frames; frameB has the higher z.
    expect(frameAtPoint(items, { x: 350, y: 100 })).toBe('frameB');
    expect(frameAtPoint(items, { x: 900, y: 900 })).toBeUndefined();
  });

  it('breaks rank ties by id', () => {
    const tied = [
      item('frameX', 'frame', [0, 0, 100, 100, 0, null], 'a0'),
      item('frameY', 'frame', [0, 0, 100, 100, 0, null], 'a0'),
    ];
    expect(frameAtPoint(tied, { x: 5, y: 5 })).toBe('frameY');
  });

  it('picks the frame by the centre of a dropped rectangle', () => {
    // Mostly over frameA, but its centre (x 340) is in the overlap: frameB wins by rank.
    expect(frameForRect(items, { x: 290, y: 50, w: 100, h: 100, r: 0 })).toBe('frameB');
    // Centre at x 280: only frameA.
    expect(frameForRect(items, { x: 230, y: 50, w: 100, h: 100, r: 0 })).toBe('frameA');
    expect(frameForRect(items, { x: 1500, y: 50, w: 100, h: 100, r: 0 })).toBeUndefined();
    expect(frameForRect(items, { x: 230, y: 50, w: 100, h: 100, r: 0 }, 'frameA')).toBeUndefined();
  });

  it('resolves an item by its stored geometry, children relative to their frame', () => {
    expect(frameForItem(items, 'childA')).toBe('frameA');
    expect(frameForItem(items, 'loose')).toBe('frameB');
    expect(frameForItem(items, 'far')).toBeUndefined();
    expect(frameForItem(items, 'frameA')).toBeUndefined();
    expect(frameForItem(items, 'nope')).toBeUndefined();
  });

  it('lists the members by parent in rank order', () => {
    expect(frameMembers(items, 'frameA')).toEqual(['childB', 'childA']);
    expect(frameMembers(items, 'frameC')).toEqual([]);
    expect(membersByFrame(items)).toEqual(new Map([['frameA', ['childB', 'childA']]]));
  });
});

describe('frame outline', () => {
  it('orders presented frames by pr and the rest by rank', () => {
    expect(presentedFrames(items)).toEqual(['frameB', 'frameA']);
    expect(frameOutline(items)).toEqual(['frameB', 'frameA', 'frameC']);
  });

  it('breaks pr ties by id', () => {
    const tied = [
      item('frameQ', 'frame', [0, 0, 1, 1, 0, null], 'a0', 'a5'),
      item('frameP', 'frame', [0, 0, 1, 1, 0, null], 'a1', 'a5'),
    ];
    expect(presentedFrames(tied)).toEqual(['frameP', 'frameQ']);
  });
});
