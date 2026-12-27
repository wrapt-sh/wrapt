import { act, renderHook } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { fakeUi } from '../test-support';
import { useTagFilterParam } from './tag-filter-url';

function setup(initial: string | undefined) {
  const ui = fakeUi();
  const write = vi.fn<(next: string | undefined) => void>();
  const view = renderHook(
    ({ param }) => {
      useTagFilterParam(ui, param, write);
    },
    { initialProps: { param: initial } },
  );
  return { ui, write, ...view };
}

describe('the ?tag= search param and the tag filter (BD7a)', () => {
  it('takes the value in the URL as the filter, and does not write it back', () => {
    const { ui, write } = setup('design,ship');
    expect(ui.tagFilter.get()).toEqual(['design', 'ship']);
    expect(write).not.toHaveBeenCalled();
  });

  it('leaves an empty URL alone: no filter, nothing written', () => {
    const { ui, write } = setup(undefined);
    expect(ui.tagFilter.get()).toEqual([]);
    expect(write).not.toHaveBeenCalled();
  });

  it('writes the filter to the URL as the person changes it', () => {
    const { ui, write, rerender } = setup(undefined);
    act(() => {
      ui.toggleTagFilter('design');
    });
    expect(write).toHaveBeenLastCalledWith('design');
    act(() => {
      ui.toggleTagFilter('ship');
    });
    expect(write).toHaveBeenLastCalledWith('design,ship');
    // The router catches up: the same value comes back and nothing more is written.
    rerender({ param: 'design,ship' });
    expect(write).toHaveBeenCalledTimes(2);
    act(() => {
      ui.setTagFilter([]);
    });
    expect(write).toHaveBeenLastCalledWith(undefined);
  });

  it('follows the URL when it changes, forward or back', () => {
    const { ui, write, rerender } = setup('a');
    expect(ui.tagFilter.get()).toEqual(['a']);
    rerender({ param: 'a,b' });
    expect(ui.tagFilter.get()).toEqual(['a', 'b']);
    rerender({ param: undefined });
    expect(ui.tagFilter.get()).toEqual([]);
    expect(write).not.toHaveBeenCalled();
  });

  it('shows the find bar for a filter that came from the URL', () => {
    const { ui } = setup('design');
    expect(ui.find.get()).toBe(true);
  });
});
