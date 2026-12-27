import { moveItems, resolveConnector, setItemText } from '@wrapt/board-engine';
import { act, fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it } from 'vitest';
import { boardExtensions, ExtensionSlot } from '../extensions';
import { fakeUi, itemId, makeBoardStore } from '../test-support';
import { setCardFaceResolver } from './card-face';
import { FindBar } from './FindBar';
import { registerFindExtensions } from './register';

const resolvers: (() => void)[] = [];
afterEach(() => {
  for (const off of resolvers.splice(0)) off();
});

function board() {
  return makeBoardStore([
    { n: 1, x: 0, y: 0, text: 'Ship the onboarding flow' },
    { n: 2, x: 400, y: 0, text: 'Onboarding emails' },
    { n: 3, x: 800, y: 0, text: 'Pricing' },
    { n: 4, t: 'ref_card', x: 0, y: 400, d: { ref: 'T-205', title: 'Secret onboarding plan' } },
  ]);
}

function open(readOnly = false) {
  const ui = fakeUi(board(), {}, readOnly);
  render(<FindBar ui={ui} />);
  act(() => {
    ui.find.set(true);
  });
  return ui;
}

describe('the find bar (BD4 T8)', () => {
  it('opens with the find state, focuses the field and closes with Escape', async () => {
    const ui = fakeUi(board());
    render(
      <>
        <div data-slot="board-canvas" tabIndex={-1} />
        <FindBar ui={ui} />
      </>,
    );
    expect(screen.queryByRole('search', { name: 'Find on board' })).toBeNull();
    act(() => {
      ui.find.set(true);
    });
    const field = screen.getByRole('textbox', { name: 'Find on board' });
    expect(field).toHaveFocus();
    await userEvent.keyboard('{Escape}');
    expect(ui.find.get()).toBe(false);
    expect(screen.queryByRole('search', { name: 'Find on board' })).toBeNull();
    expect(document.querySelector('[data-slot="board-canvas"]')).toHaveFocus();
  });

  it('searches the live document, shows "n of m" and selects the first hit', async () => {
    const ui = open();
    await userEvent.type(screen.getByRole('textbox', { name: 'Find on board' }), 'ONBOARDING');
    expect(screen.getByText('1 of 2')).toBeInTheDocument();
    expect(ui.session.store.selection).toEqual([itemId(1)]);
    // The document changes under the open bar: the count follows.
    act(() => {
      setItemText(ui.session.store, itemId(3), 'More onboarding');
    });
    expect(screen.getByText('1 of 3')).toBeInTheDocument();
  });

  it('cycles with Enter and Shift+Enter, wrapping, and selects and zooms to the item', async () => {
    const ui = open();
    const store = ui.session.store;
    await userEvent.type(screen.getByRole('textbox', { name: 'Find on board' }), 'onboarding');
    await userEvent.keyboard('{Enter}');
    expect(screen.getByText('2 of 2')).toBeInTheDocument();
    expect(store.selection).toEqual([itemId(2)]);
    const viewport = store.viewport;
    await userEvent.keyboard('{Enter}');
    expect(screen.getByText('1 of 2')).toBeInTheDocument();
    expect(store.selection).toEqual([itemId(1)]);
    expect(store.viewport).not.toBe(viewport);
    await userEvent.keyboard('{Shift>}{Enter}{/Shift}');
    expect(screen.getByText('2 of 2')).toBeInTheDocument();
    expect(store.selection).toEqual([itemId(2)]);
  });

  it('brings a found connector into view by its route, also after its ends moved', async () => {
    const store = makeBoardStore([
      { n: 1, x: 0, y: 0 },
      {
        n: 2,
        t: 'connector',
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        c: {
          a: { i: itemId(1), s: 'r', o: 0.5 },
          b: { i: itemId(3), s: 'l', o: 0.5 },
          shape: 'straight',
          lb: 'hand-off',
        },
      },
      { n: 3, x: 300, y: 0 },
    ]);
    const ui = fakeUi(store);
    render(<FindBar ui={ui} />);
    act(() => {
      ui.find.set(true);
    });
    act(() => {
      moveItems(store, [itemId(3)], 6000, 4000);
    });
    await userEvent.type(screen.getByRole('textbox', { name: 'Find on board' }), 'hand-off');
    expect(store.selection).toEqual([itemId(2)]);
    const bbox = resolveConnector(store.items(), itemId(2))?.bbox;
    if (!bbox) throw new Error('connector not resolved');
    const { x, y, zoom } = store.viewport;
    expect((bbox.x + bbox.w / 2) * zoom + x).toBeCloseTo(720, 5);
    expect((bbox.y + bbox.h / 2) * zoom + y).toBeCloseTo(450, 5);
  });

  it('says "No results" for a query without a match', async () => {
    open();
    await userEvent.type(screen.getByRole('textbox', { name: 'Find on board' }), 'zebra');
    expect(screen.getByText('No results')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Next result' })).toBeDisabled();
  });

  it('does not let the browser find open on Cmd+F inside the bar', () => {
    open();
    const field = screen.getByRole('textbox', { name: 'Find on board' });
    const notPrevented = fireEvent.keyDown(field, { key: 'f', metaKey: true });
    expect(notPrevented).toBe(false);
  });

  it('works in read-only mode', async () => {
    const ui = open(true);
    await userEvent.type(screen.getByRole('textbox', { name: 'Find on board' }), 'pricing');
    expect(screen.getByText('1 of 1')).toBeInTheDocument();
    expect(ui.session.store.selection).toEqual([itemId(3)]);
  });

  it('never matches a card whose display is unavailable, and matches it once it is readable', async () => {
    open();
    const field = screen.getByRole('textbox', { name: 'Find on board' });
    await userEvent.type(field, 'secret');
    expect(screen.getByText('No results')).toBeInTheDocument();
    await userEvent.clear(field);
    await userEvent.type(field, 'T-205');
    expect(screen.getByText('No results')).toBeInTheDocument();
    // The entity becomes readable: the open bar searches again with the new projection.
    act(() => {
      resolvers.push(
        setCardFaceResolver(() => ({ available: true, title: 'Secret onboarding plan' })),
      );
    });
    expect(screen.getByText('1 of 1')).toBeInTheDocument();
    // Access is revoked: the card is gone from the results.
    act(() => {
      resolvers.push(setCardFaceResolver(() => ({ available: false, title: '' })));
    });
    expect(screen.getByText('No results')).toBeInTheDocument();
  });

  it('plugs into the overlay slot and unplugs', () => {
    const ui = fakeUi(board());
    const off = registerFindExtensions();
    render(<ExtensionSlot ui={ui} slot="overlays" />);
    act(() => {
      ui.find.set(true);
    });
    expect(screen.getByRole('search', { name: 'Find on board' })).toBeInTheDocument();
    act(() => {
      off();
    });
    expect(screen.queryByRole('search', { name: 'Find on board' })).toBeNull();
    expect(boardExtensions.overlays.list().some((r) => r.id === 'find.bar')).toBe(false);
  });
});
