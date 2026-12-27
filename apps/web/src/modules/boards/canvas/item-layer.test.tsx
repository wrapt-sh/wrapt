import { setItemStyle } from '@wrapt/board-engine';
import { act, render } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ItemLayer } from './ItemLayer';
import type { ItemViewProps } from './items/Item';
import { fakeUi, itemId, makeBoardStore } from './test-support';

const renders = vi.hoisted(() => new Map<string, number>());

vi.mock('./items/Sticky', () => ({
  Sticky: (view: ItemViewProps) => {
    renders.set(view.item.id, (renders.get(view.item.id) ?? 0) + 1);
    return <div data-testid="sticky" data-id={view.item.id} data-dim={String(view.dim === true)} />;
  },
}));

const COUNT = 30;

describe('the item layer re-renders only the items that changed (F14)', () => {
  beforeEach(() => {
    renders.clear();
  });

  function setup() {
    const store = makeBoardStore(
      Array.from({ length: COUNT }, (_, index) => ({
        n: index + 1,
        x: index * 120,
        y: 0,
        d: index === 0 ? { tags: ['design'] } : {},
      })),
    );
    const ids = Array.from({ length: COUNT }, (_, index) => itemId(index + 1));
    const ui = fakeUi(store);
    const view = render(<ItemLayer ui={ui} ids={ids} />);
    return { store, ui, ids, view };
  }

  it('renders only the sticky whose style changed', () => {
    const { store } = setup();
    expect(renders.size).toBe(COUNT);
    renders.clear();
    act(() => {
      setItemStyle(store, [itemId(7)], { color: '#3b6fd8' });
    });
    expect(Array.from(renders.keys())).toEqual([itemId(7)]);
    expect(renders.get(itemId(7))).toBe(1);
  });

  it('dims the items that carry none of the chosen tags', () => {
    const { ui, view } = setup();
    act(() => {
      ui.setTagFilter(['design']);
    });
    const dimmed = Array.from(
      view.container.querySelectorAll<HTMLElement>('[data-dim="true"]'),
      (el) => el.dataset['id'],
    );
    expect(dimmed).toHaveLength(COUNT - 1);
    expect(dimmed).not.toContain(itemId(1));
  });
});
