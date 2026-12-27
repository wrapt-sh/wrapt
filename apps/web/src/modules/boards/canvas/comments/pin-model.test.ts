import { describe, expect, it, vi } from 'vitest';
import {
  buildPins,
  commentAnchorFor,
  filterPins,
  jumpRect,
  pinById,
  pinWorldPoint,
  stackIndexes,
  visiblePins,
  type ThreadLike,
} from './pin-model';

vi.mock('@/shell/sdk', async () => ({
  parseCommentAnchor: (await vi.importActual<typeof import('@/shell/sdk')>('@/shell/sdk'))
    .parseCommentAnchor,
}));

const thread = (
  id: string,
  anchor: ThreadLike['root']['anchor'],
  replies = 0,
  extra: Partial<ThreadLike['root']> = {},
): ThreadLike => ({
  root: {
    id,
    anchor,
    resolved_at: null,
    deleted_at: null,
    body_md: `Root ${id}`,
    author_user_id: 'u1',
    ...extra,
  },
  replies: Array.from({ length: replies }, () => ({ deleted_at: null })),
});

describe('buildPins', () => {
  it('turns anchored roots into pins with the count of root plus replies', () => {
    const pins = buildPins([
      thread('t1', { item: 'item1' }, 2),
      thread('t2', { x: 10, y: -20 }),
      thread('board', null, 3),
    ]);
    expect(pins).toHaveLength(2);
    expect(pins[0]).toMatchObject({
      id: 't1',
      count: 3,
      resolved: false,
      target: { kind: 'item', itemId: 'item1' },
    });
    expect(pins[1]).toMatchObject({
      id: 't2',
      count: 1,
      target: { kind: 'point', x: 10, y: -20 },
    });
  });

  it('does not count deleted comments, and drops a thread with none left', () => {
    const live: ThreadLike = {
      ...thread('t1', { item: 'a' }, 0),
      replies: [{ deleted_at: '2026-11-01T10:00:00Z' }],
    };
    const gone = thread('t2', { item: 'b' }, 0, { deleted_at: '2026-11-01T10:00:00Z' });
    const pins = buildPins([live, gone]);
    expect(pins.map((pin) => [pin.id, pin.count])).toEqual([['t1', 1]]);
  });

  it('ignores anchors that are not an item id or a point', () => {
    expect(
      buildPins([
        thread('t1', 'not-an-item'),
        thread('t2', '#a'),
        thread('t3', { item: '' }),
        thread('t4', { item: 7 }),
      ]),
    ).toEqual([]);
  });

  it('marks resolved threads and hides them on the canvas', () => {
    const pins = buildPins([
      thread('open', { item: 'a' }),
      thread('done', { item: 'b' }, 1, { resolved_at: '2026-11-01T10:00:00Z' }),
    ]);
    expect(pins.find((pin) => pin.id === 'done')?.resolved).toBe(true);
    expect(visiblePins(pins).map((pin) => pin.id)).toEqual(['open']);
  });
});

describe('the Open and Resolved filter', () => {
  const pins = buildPins([
    thread('a', { item: 'a' }),
    thread('b', { x: 1, y: 2 }, 1, { resolved_at: '2026-11-01T10:00:00Z' }),
    thread('c', { item: 'c' }),
  ]);
  it('lists open threads, then resolved ones', () => {
    expect(filterPins(pins, 'open').map((pin) => pin.id)).toEqual(['a', 'c']);
    expect(filterPins(pins, 'resolved').map((pin) => pin.id)).toEqual(['b']);
  });
});

describe('where a pin sits', () => {
  const rects = new Map([['a', { x: 100, y: 50, w: 200, h: 80 }]]);
  const rectOf = (id: string) => rects.get(id);
  const [item, point, missing] = buildPins([
    thread('t1', { item: 'a' }),
    thread('t2', { x: 7, y: 9 }),
    thread('t3', { item: 'gone' }),
  ]);

  it('puts an item pin on the item’s top-right corner and a point pin on the point', () => {
    expect(item && pinWorldPoint(item, rectOf)).toEqual({ x: 300, y: 50 });
    expect(point && pinWorldPoint(point, rectOf)).toEqual({ x: 7, y: 9 });
  });

  it('has no place for a pin whose item was deleted', () => {
    expect(missing && pinWorldPoint(missing, rectOf)).toBeNull();
    expect(missing && jumpRect(missing, rectOf)).toBeNull();
  });

  it('jumps to the item’s rectangle, or to a small area around a point', () => {
    expect(item && jumpRect(item, rectOf)).toEqual({ x: 100, y: 50, w: 200, h: 80 });
    expect(point && jumpRect(point, rectOf)).toEqual({ x: -73, y: -71, w: 160, h: 160 });
  });
});

describe('the anchor a request makes', () => {
  it('anchors to the item when there is one, else to the point', () => {
    expect(commentAnchorFor({ point: { x: 4, y: 5 }, itemId: 'abc123' })).toEqual({
      item: 'abc123',
    });
    expect(commentAnchorFor({ point: { x: 4.4, y: 5.6 } })).toEqual({ x: 4.4, y: 5.6 });
  });
});

describe('threads that share an anchor', () => {
  const pins = buildPins([
    thread('old', { item: 'a' }, 1, { resolved_at: '2026-11-01T10:00:00Z' }),
    thread('new', { item: 'a' }),
    thread('else', { item: 'b' }),
    thread('spot', { x: 1, y: 2 }),
    thread('spot2', { x: 1, y: 2 }),
  ]);

  it('keeps one pin per root, and finds each by its root id', () => {
    expect(pins.map((pin) => pin.id)).toEqual(['old', 'new', 'else', 'spot', 'spot2']);
    expect(pinById(pins, 'new')).toMatchObject({ id: 'new', resolved: false, count: 1 });
    expect(pinById(pins, 'old')).toMatchObject({ id: 'old', resolved: true, count: 2 });
    expect(pinById(pins, 'missing')).toBeUndefined();
  });

  it('stacks the visible pins of one anchor side by side, from the first', () => {
    const stack = stackIndexes(visiblePins(pins));
    expect([...stack]).toEqual([
      ['new', 0],
      ['else', 0],
      ['spot', 0],
      ['spot2', 1],
    ]);
  });
});
