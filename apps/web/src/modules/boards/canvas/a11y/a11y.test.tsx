import { addItem, deleteItems, setGeometry } from '@wrapt/board-engine';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import * as Y from 'yjs';
import type { BoardUi } from '../board-ui';
import { Canvas } from '../Canvas';
import { BoardUiContext } from '../ui-hooks';
import { useBoardShortcuts } from '../shortcuts';
import { fakeUi, itemId, makeBoardStore } from '../test-support';
import { installFakeShortcutSdk } from '../../shortcuts/fake-registry';
import { BoardSemantics, CANVAS_ID } from './ItemList';

// The registry hooks are the module's fake (the real registry is covered by the shell's tests).
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  ...(await import('../../shortcuts/fake-registry')).fakeShortcutSdk,
}));

let uninstall: () => void = () => undefined;
beforeEach(() => {
  uninstall = installFakeShortcutSdk();
});
afterEach(() => {
  uninstall();
});

/** The board's accessibility layer and a stand-in canvas, under a fake shortcut registry. */
function Surface({ ui, synced = false }: { ui: BoardUi; synced?: boolean }) {
  useBoardShortcuts(ui);
  return (
    <div>
      <BoardSemantics ui={ui} synced={synced} personName={() => 'Tom Weber'} />
      {/* A deliberate stand-in for the real canvas, which is focusable. */}
      {/* eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex */}
      <div id={CANVAS_ID} role="application" aria-label="Board canvas" tabIndex={0} />
    </div>
  );
}

/** The same layer beside the real canvas (what the board screen mounts). */
function RealSurface({ ui }: { ui: BoardUi }) {
  useBoardShortcuts(ui);
  return (
    <BoardUiContext value={ui}>
      <BoardSemantics ui={ui} synced={false} personName={() => 'Tom Weber'} />
      <Canvas ui={ui} />
    </BoardUiContext>
  );
}

function mount(ui: BoardUi, synced = false) {
  return render(<Surface ui={ui} synced={synced} />);
}

const ITEMS = [
  { n: 1, t: 'frame' as const, x: 0, y: 0, w: 600, h: 400, d: { title: 'Retro' } },
  { n: 2, x: 20, y: 40, text: 'Calm releases', parent: 1 },
  { n: 3, x: 700, y: 40, text: 'Loose idea' },
];

const listbox = () => screen.getByRole('listbox', { name: 'Board items' });
const OPTION_NAMES: Record<number, RegExp> = {
  1: /^Frame: Retro/,
  2: /^Sticky note: Calm releases/,
  3: /^Sticky note: Loose idea/,
};
const option = (n: number) => screen.getByRole('option', { name: OPTION_NAMES[n] as RegExp });

describe('the item list over the real canvas (BD7c1 M5)', () => {
  it.each([
    ['offscreen', { x: 0, y: 0, zoom: 1 }, 5000],
    ['at low zoom (canvas mode)', { x: 0, y: 0, zoom: 0.25 }, 700],
  ])('Enter edits an item that was %s when it was chosen', async (_name, viewport, at) => {
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(null);
    const store = makeBoardStore([
      { n: 1, x: 0, y: 0, text: 'Near' },
      { n: 2, x: at, y: at, text: 'Far away' },
    ]);
    const ui = fakeUi(store);
    store.setViewport(viewport);
    render(<RealSurface ui={ui} />);
    const user = userEvent.setup();
    await user.tab();
    await user.keyboard('{ArrowDown}{Enter}');
    expect(store.selection).toEqual([itemId(2)]);
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(ui.state.get().editingId).toBe(itemId(2));
    });
    // The editor is mounted, so the canvas does not cancel the editing.
    expect(document.querySelector(`[data-bi="${itemId(2)}"]`)).not.toBeNull();
    expect(store.viewport.zoom).toBeGreaterThanOrEqual(0.3);
  });
});

describe('the item list (BD7c1 C3)', () => {
  it('names the items from the document, with kind, frame and position', () => {
    mount(fakeUi(makeBoardStore(ITEMS)));
    const options = screen.getAllByRole('option');
    expect(options.map((o) => o.getAttribute('aria-label'))).toEqual([
      'Frame: Retro, 1 of 3',
      'Sticky note: Calm releases, in frame Retro, 2 of 3',
      'Sticky note: Loose idea, 3 of 3',
    ]);
    expect(options.map((o) => o.getAttribute('aria-posinset'))).toEqual(['1', '2', '3']);
    expect(options[0]).toHaveAttribute('aria-setsize', '3');
    expect(document.body.textContent).not.toContain(itemId(2));
  });

  it('keeps one tab stop and moves the active option with the arrow keys, Home and End', async () => {
    mount(fakeUi(makeBoardStore(ITEMS)));
    const user = userEvent.setup();
    await user.tab();
    expect(listbox()).toHaveFocus();
    const options = screen.getAllByRole('option');
    expect(listbox()).toHaveAttribute('aria-activedescendant', options[0]?.id);
    await user.keyboard('{ArrowDown}');
    expect(listbox()).toHaveAttribute('aria-activedescendant', options[1]?.id);
    await user.keyboard('{End}');
    expect(listbox()).toHaveAttribute('aria-activedescendant', options[2]?.id);
    await user.keyboard('{ArrowDown}');
    expect(listbox()).toHaveAttribute('aria-activedescendant', options[2]?.id);
    await user.keyboard('{Home}');
    expect(listbox()).toHaveAttribute('aria-activedescendant', options[0]?.id);
    // Focus order: the list, then the canvas.
    await user.tab();
    expect(screen.getByRole('application', { name: 'Board canvas' })).toHaveFocus();
  });

  it('makes the active descendant follow the selection', () => {
    const ui = fakeUi(makeBoardStore(ITEMS));
    mount(ui);
    act(() => {
      ui.session.store.select([itemId(3)]);
    });
    expect(listbox()).toHaveAttribute('aria-activedescendant', option(3).id);
    expect(option(3)).toHaveAttribute('aria-selected', 'true');
    expect(option(1)).toHaveAttribute('aria-selected', 'false');
  });

  it('browses without nudging, then selects and hands the canvas the board keys', async () => {
    const ui = fakeUi(makeBoardStore(ITEMS));
    const store = ui.session.store;
    mount(ui);
    const user = userEvent.setup();
    const x = (n: number) => store.item(itemId(n))?.g[0] ?? NaN;
    act(() => {
      store.select([itemId(3)]);
    });
    // Browse mode: the arrows belong to the list, so the selected item does not move.
    await user.tab();
    expect(listbox()).toHaveFocus();
    const start = x(3);
    await user.keyboard('{ArrowUp}');
    await user.keyboard('{ArrowRight}');
    expect(x(3)).toBe(start);
    expect(listbox()).toHaveAttribute(
      'aria-activedescendant',
      screen.getAllByRole('option')[1]?.id,
    );

    // Enter selects the active option and moves focus to the canvas; it does not start editing.
    await user.keyboard('{Enter}');
    expect(store.selection).toEqual([itemId(2)]);
    expect(screen.getByRole('application', { name: 'Board canvas' })).toHaveFocus();
    expect(ui.state.get().editingId).toBeNull();

    // Manipulate mode: the board's own keys, through the registry. An arrow nudges.
    const before = x(2);
    await user.keyboard('{ArrowRight}');
    expect(x(2)).toBeGreaterThan(before);
    // Enter edits, as it does today.
    await user.keyboard('{Enter}');
    expect(ui.state.get().editingId).toBe(itemId(2));
    act(() => {
      ui.stopEditing();
    });

    // Escape returns to the list at the same item.
    await user.keyboard('{Escape}');
    expect(listbox()).toHaveFocus();
    expect(listbox()).toHaveAttribute('aria-activedescendant', option(2).id);
  });

  it('takes no key while it does not have focus', async () => {
    const ui = fakeUi(makeBoardStore(ITEMS));
    const store = ui.session.store;
    mount(ui);
    const user = userEvent.setup();
    act(() => {
      store.select([itemId(3)]);
    });
    act(() => {
      document.getElementById(CANVAS_ID)?.focus();
    });
    const before = store.item(itemId(3))?.g[0] ?? NaN;
    await user.keyboard('{ArrowRight}');
    expect(store.item(itemId(3))?.g[0]).toBeGreaterThan(before);
    expect(listbox()).toHaveAttribute('aria-activedescendant', option(3).id);
  });
});

describe('the live region (BD7c1 C3)', () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  const status = () => screen.getByRole('status');

  it('announces the own selection', () => {
    const ui = fakeUi(makeBoardStore(ITEMS));
    mount(ui);
    expect(status()).toBeEmptyDOMElement();
    act(() => {
      ui.session.store.select([itemId(2)]);
    });
    expect(status()).toHaveTextContent('Selected Sticky note: Calm releases');
    act(() => {
      ui.session.store.select([itemId(2), itemId(3)]);
    });
    expect(status()).toHaveTextContent('2 items selected');
    act(() => {
      ui.session.store.clearSelection();
    });
    expect(status()).toHaveTextContent('Selection cleared');
  });

  function remoteOf(doc: Y.Doc) {
    const other = new Y.Doc();
    Y.applyUpdate(other, Y.encodeStateAsUpdate(doc));
    return {
      doc: other,
      send: () => {
        act(() => {
          Y.applyUpdate(doc, Y.encodeStateAsUpdate(other, Y.encodeStateVector(doc)));
        });
      },
    };
  }

  it('announces remote changes anonymously, coalesced, and names a creator on creation', () => {
    vi.useFakeTimers();
    const ui = fakeUi(makeBoardStore(ITEMS));
    const store = ui.session.store;
    mount(ui, true);
    const remote = remoteOf(store.doc);
    setGeometry(remote.doc, itemId(2), [50, 50, 100, 100, 0, null]);
    setGeometry(remote.doc, itemId(3), [60, 60, 100, 100, 0, null]);
    remote.send();
    expect(status()).toBeEmptyDOMElement();
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    expect(status()).toHaveTextContent('2 items moved');
    expect(status()).not.toHaveTextContent('Tom Weber');

    deleteItems(remote.doc, [itemId(1)], { frameChildren: 'keep' });
    remote.send();
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    expect(status()).toHaveTextContent('A frame was deleted');

    addItem(remote.doc, {
      id: itemId(20),
      t: 'sticky',
      g: [0, 0, 100, 100, 0, null],
      z: 'c9',
      by: 'someone',
      ts: 1,
    });
    remote.send();
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    expect(status()).toHaveTextContent('A sticky note was added by Tom Weber');
  });

  it('does not announce the own edits as remote', () => {
    vi.useFakeTimers();
    const ui = fakeUi(makeBoardStore(ITEMS));
    const store = ui.session.store;
    mount(ui, true);
    act(() => {
      store.transact(() => {
        setGeometry(store.doc, itemId(3), [5, 5, 100, 100, 0, null]);
      });
      vi.advanceTimersByTime(2000);
    });
    expect(status()).toBeEmptyDOMElement();
  });
});
