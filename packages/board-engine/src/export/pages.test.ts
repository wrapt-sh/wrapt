import { describe, expect, it } from 'vitest';
import { paintFixture } from '../painter/fixtures.ts';
import type { BoardItem, Geometry } from '../model/types.ts';
import { framePages, wholeBoardPage } from './pages.ts';

function frame(id: string, g: Geometry, pr: string | null = null, title?: string): BoardItem {
  return {
    ...paintFixture(id, 'frame', g, title === undefined ? {} : { d: { title } }),
    pr,
  };
}

function sticky(id: string, g: Geometry, z = 'a0'): BoardItem {
  return paintFixture(id, 'sticky', g, { z, text: id });
}

describe('framePages', () => {
  it('orders presented frames by rank, then the others by y then x', () => {
    const items = [
      frame('f-late', [0, 500, 100, 100, 0, null]),
      frame('f-right', [600, 0, 100, 100, 0, null]),
      frame('f-left', [0, 0, 100, 100, 0, null]),
      frame('f-two', [900, 900, 100, 100, 0, null], 'a2'),
      frame('f-one', [900, 0, 100, 100, 0, null], 'a1'),
    ];
    expect(framePages(items, { onlyPresented: false }).map((p) => p.frameId)).toEqual([
      'f-one',
      'f-two',
      'f-left',
      'f-right',
      'f-late',
    ]);
  });

  it('keeps only presented frames when asked', () => {
    const items = [
      frame('a', [0, 0, 100, 100, 0, null], 'a2'),
      frame('b', [200, 0, 100, 100, 0, null]),
      frame('c', [400, 0, 100, 100, 0, null], 'a1'),
    ];
    expect(framePages(items, { onlyPresented: true }).map((p) => p.frameId)).toEqual(['c', 'a']);
    expect(framePages(items, { onlyPresented: false })).toHaveLength(3);
  });

  it('includes the children of a frame by parent, in stack order', () => {
    const items = [
      frame('f', [100, 100, 400, 300, 0, null]),
      sticky('top', [10, 10, 50, 50, 0, 'f'], 'a2'),
      sticky('bottom', [20, 20, 50, 50, 0, 'f'], 'a1'),
      sticky('loose', [0, 0, 50, 50, 0, null]),
    ];
    const [page] = framePages(items, { onlyPresented: false });
    expect(page?.ids).toEqual(['f', 'bottom', 'top']);
    expect(page?.bounds).toEqual({ x: 100, y: 100, w: 400, h: 300 });
  });

  it('keeps an empty frame as a page', () => {
    const pages = framePages([frame('f', [0, 0, 10, 20, 0, null])], { onlyPresented: false });
    expect(pages).toHaveLength(1);
    expect(pages[0]?.ids).toEqual(['f']);
  });

  it('titles a frame from its data and names an untitled one by its place', () => {
    const items = [
      frame('a', [0, 0, 10, 10, 0, null], 'a1', '  Intro  '),
      frame('b', [100, 0, 10, 10, 0, null], 'a2'),
      frame('c', [200, 0, 10, 10, 0, null], null, ''),
    ];
    expect(framePages(items, { onlyPresented: false }).map((p) => p.title)).toEqual([
      'Intro',
      'Frame 2',
      'Frame 3',
    ]);
  });

  it('gives no pages for a board without frames', () => {
    const loose = [sticky('s', [0, 0, 10, 10, 0, null])];
    expect(framePages(loose, { onlyPresented: false })).toEqual([]);
    expect(framePages([], { onlyPresented: true })).toEqual([]);
  });
});

describe('wholeBoardPage', () => {
  it('covers every item with the export padding', () => {
    const items = [
      sticky('a', [0, 0, 100, 100, 0, null]),
      sticky('b', [500, 300, 100, 100, 0, null]),
    ];
    const page = wholeBoardPage(items);
    expect(page?.bounds).toEqual({ x: -32, y: -32, w: 664, h: 464 });
    expect(page?.ids).toEqual(['a', 'b']);
  });

  it('is null for an empty board', () => {
    expect(wholeBoardPage([])).toBeNull();
  });
});
