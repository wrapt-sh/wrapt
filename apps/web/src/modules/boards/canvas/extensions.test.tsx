import { act, render, screen } from '@testing-library/react';
import { Trash2 } from 'lucide-react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ItemMenu, itemMenuEntries } from '../components/shell/ItemMenu';
import { boardExtensions, ExtensionSlot, Registry } from './extensions';
import { Overlay } from './Overlay';
import { fakeUi, itemId, makeBoardStore } from './test-support';

const undo: Array<() => void> = [];
afterEach(() => {
  for (const off of undo.splice(0)) off();
});

function track(off: () => void): () => void {
  undo.push(off);
  return off;
}

describe('the registry of an extension slot (BD4 T0)', () => {
  it('keeps the order of first registration, replaces by id and notifies', () => {
    const registry = new Registry<string>();
    const listener = vi.fn();
    registry.subscribe(listener);
    const offA = registry.register('a', 'one');
    registry.register('b', 'two');
    registry.register('a', 'three');
    expect(registry.list()).toEqual([
      { id: 'a', entry: 'three' },
      { id: 'b', entry: 'two' },
    ]);
    expect(listener).toHaveBeenCalledTimes(3);
    // The removal of a replaced registration does not remove its replacement.
    offA();
    expect(registry.list().map((r) => r.id)).toEqual(['a', 'b']);
  });

  it('removes a registration with the function it returned', () => {
    const registry = new Registry<string>();
    const off = registry.register('a', 'one');
    off();
    expect(registry.list()).toEqual([]);
  });

  it('returns the same list until something changes', () => {
    const registry = new Registry<string>();
    registry.register('a', 'one');
    expect(registry.list()).toBe(registry.list());
  });
});

describe('the panel and overlay slots', () => {
  it('draws the registered panels in order, and stops when one is removed', () => {
    const ui = fakeUi();
    track(boardExtensions.panels.register('one', () => <aside aria-label="Frames" />));
    const off = track(boardExtensions.panels.register('two', () => <aside aria-label="Other" />));
    render(<ExtensionSlot ui={ui} slot="panels" />);
    expect(screen.getAllByRole('complementary').map((el) => el.getAttribute('aria-label'))).toEqual(
      ['Frames', 'Other'],
    );
    act(() => {
      off();
    });
    expect(screen.queryByLabelText('Other')).toBeNull();
    expect(screen.getByLabelText('Frames')).toBeInTheDocument();
  });

  it('draws the registered overlays over the canvas, with no pointer events on the box', () => {
    const ui = fakeUi();
    const { container } = render(<Overlay ui={ui} />);
    expect(container.querySelector('[data-slot="overlay-slots"]')).toBeNull();
    act(() => {
      track(
        boardExtensions.overlays.register('present', () => (
          <div data-bd-ui="" role="dialog" aria-label="Present" />
        )),
      );
    });
    const box = container.querySelector('[data-slot="overlay-slots"]');
    expect(box).not.toBeNull();
    expect(box?.className).toContain('pointer-events-none');
    expect(screen.getByRole('dialog', { name: 'Present' })).toBeInTheDocument();
  });
});

describe('the item menu extras', () => {
  const sticky = { n: 1, x: 100, y: 100, w: 150, h: 150, text: 'idea' };

  it('adds the registered entries before Delete', () => {
    const run = vi.fn();
    track(
      boardExtensions.itemMenuExtras.register('convert', (_ui, id) => [
        { id: 'convert', label: `Convert ${id}`, icon: Trash2, run },
      ]),
    );
    const ui = fakeUi(makeBoardStore([sticky]));
    const ids = itemMenuEntries(ui, itemId(1)).map((entry) => entry.id);
    expect(ids.indexOf('convert')).toBeGreaterThan(ids.indexOf('back'));
    expect(ids.indexOf('convert')).toBe(ids.length - 2);
    expect(ids[ids.length - 1]).toBe('delete');
  });

  it('shows them in the open menu and runs them', () => {
    const run = vi.fn();
    track(
      boardExtensions.itemMenuExtras.register('convert', () => [
        { id: 'convert', label: 'Convert to task', icon: Trash2, run },
      ]),
    );
    const ui = fakeUi(makeBoardStore([sticky]));
    render(<ItemMenu ui={ui} />);
    act(() => {
      ui.openMenu(itemId(1), { x: 10, y: 10 });
    });
    const entry = screen.getByRole('menuitem', { name: /Convert to task/ });
    act(() => {
      entry.click();
    });
    expect(run).toHaveBeenCalledTimes(1);
  });

  it('lets a connector be edited: Edit text names its label', () => {
    const store = makeBoardStore([
      {
        n: 2,
        t: 'connector',
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        c: { a: { x: 0, y: 0 }, b: { x: 200, y: 0 }, shape: 'straight' },
      },
    ]);
    const ui = fakeUi(store);
    const edit = itemMenuEntries(ui, itemId(2)).find((entry) => entry.id === 'edit');
    expect(edit?.disabled).toBe(false);
    edit?.run();
    expect(ui.state.get().editingId).toBe(itemId(2));
  });
});
