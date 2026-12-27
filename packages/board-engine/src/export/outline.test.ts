import { describe, expect, it } from 'vitest';
import type { CardFaceResolver } from '../model/search.ts';
import type { BoardItem, Geometry, ItemType } from '../model/types.ts';
import { paintFixture } from '../painter/fixtures.ts';
import { boardOutline } from './outline.ts';

function make(
  id: string,
  t: ItemType,
  g: Geometry,
  extra: Partial<Pick<BoardItem, 'text' | 'd' | 'c'>> = {},
  pr: string | null = null,
): BoardItem {
  return { ...paintFixture(id, t, g, extra), pr };
}

function frame(id: string, g: Geometry, title: string | undefined, pr: string | null): BoardItem {
  return make(id, 'frame', g, title === undefined ? {} : { d: { title } }, pr);
}

describe('boardOutline', () => {
  it('writes the title, frames in presentation order, then the items outside frames', () => {
    const items = [
      frame('f2', [0, 0, 500, 500, 0, null], 'Second', 'a2'),
      frame('f1', [600, 0, 500, 500, 0, null], 'First', 'a1'),
      make('s1', 'sticky', [10, 10, 50, 50, 0, 'f1'], { text: 'In first' }),
      make('s2', 'sticky', [10, 10, 50, 50, 0, 'f2'], { text: 'In second' }),
      make('s3', 'text', [2000, 0, 50, 50, 0, null], { text: 'Loose' }),
    ];
    expect(boardOutline(items, { title: 'Roadmap' })).toBe(
      [
        '# Roadmap',
        '',
        '## First',
        '- In first',
        '',
        '## Second',
        '- In second',
        '',
        '## Not in a frame',
        '- Loose',
        '',
      ].join('\n'),
    );
  });

  it('orders items by y then x and uses the first non-empty line of a text', () => {
    const items = [
      make('b', 'sticky', [300, 0, 50, 50, 0, null], { text: 'right' }),
      make('c', 'sticky', [0, 100, 50, 50, 0, null], { text: '\n\n  second line first  \nmore' }),
      make('a', 'sticky', [0, 0, 50, 50, 0, null], { text: 'left' }),
    ];
    expect(boardOutline(items, { title: 'T' })).toBe(
      '# T\n\n## Not in a frame\n- left\n- right\n- second line first\n',
    );
  });

  it('escapes Markdown in titles, frame names and text', () => {
    const items = [
      frame('f', [0, 0, 100, 100, 0, null], 'A *bold* [x]', null),
      make('s', 'sticky', [0, 0, 10, 10, 0, 'f'], { text: 'use ~~this~~ \\ [[T-1]]' }),
    ];
    expect(boardOutline(items, { title: 'Q1 *plan*\nsecond' })).toBe(
      '# Q1 \\*plan\\*\n\n## A \\*bold\\* \\[x\\]\n- use \\~\\~this\\~\\~ \\\\ \\[\\[T-1\\]\\]\n',
    );
  });

  it('names an untitled frame and an untitled board', () => {
    const items = [
      frame('f', [0, 0, 100, 100, 0, null], undefined, null),
      make('s', 'sticky', [0, 0, 10, 10, 0, 'f'], { text: 'x' }),
    ];
    expect(boardOutline(items, { title: '  ' })).toBe('# Untitled board\n\n## Frame 1\n- x\n');
  });

  it('shows a card by its title and an image by its caption, and skips the rest', () => {
    const items = [
      make('card', 'card', [0, 0, 10, 10, 0, null], { d: { title: 'Card title' } }),
      make('titleless', 'card', [0, 20, 10, 10, 0, null], { text: 'Body only' }),
      make('img', 'image', [0, 40, 10, 10, 0, null], { text: 'A caption' }),
      make('bare', 'image', [0, 60, 10, 10, 0, null], { d: { file: 'x' } }),
      make('conn', 'connector', [0, 80, 10, 10, 0, null], { c: { lb: 'label' } }),
      make('blank', 'sticky', [0, 100, 10, 10, 0, null], { text: '  \n ' }),
      make('shape', 'shape', [0, 120, 10, 10, 0, null], {}),
      make('stroke', 'stroke', [0, 140, 10, 10, 0, null], {}),
    ];
    expect(boardOutline(items, { title: 'T' })).toBe(
      '# T\n\n## Not in a frame\n- Card title\n- Body only\n- Image: A caption\n',
    );
  });

  it('shows a Wrapt card as its key plus the resolved title', () => {
    const items = [
      make('r1', 'ref_card', [0, 0, 10, 10, 0, null], { d: { ref: 'T-12', title: 'stale' } }),
      make('r2', 'ref_card', [0, 20, 10, 10, 0, null], { d: { ref: 'T-13' } }),
      make('r3', 'ref_card', [0, 40, 10, 10, 0, null], { d: { ref: 'T-14' } }),
    ];
    const cardFace: CardFaceResolver = (item) =>
      item.id === 'r1'
        ? { available: true, title: 'Fix login' }
        : item.id === 'r2'
          ? { available: true, title: '' }
          : { available: false, title: 'secret' };
    expect(boardOutline(items, { title: 'T', cardFace })).toBe(
      '# T\n\n## Not in a frame\n- [[T-12]] Fix login\n- [[T-13]]\n- Unavailable card\n',
    );
    // Without a resolver the stored title is never used.
    expect(boardOutline(items, { title: 'T' })).toBe(
      '# T\n\n## Not in a frame\n- [[T-12]]\n- [[T-13]]\n- [[T-14]]\n',
    );
  });

  it('leaves out empty sections, including an empty frame and the loose section', () => {
    const items = [
      frame('empty', [0, 0, 100, 100, 0, null], 'Empty', 'a1'),
      frame('full', [200, 0, 100, 100, 0, null], 'Full', 'a2'),
      make('s', 'sticky', [0, 0, 10, 10, 0, 'full'], { text: 'x' }),
      make('conn', 'connector', [0, 0, 10, 10, 0, null], {}),
    ];
    expect(boardOutline(items, { title: 'T' })).toBe('# T\n\n## Full\n- x\n');
    expect(boardOutline([], { title: 'T' })).toBe('# T\n');
  });
});
