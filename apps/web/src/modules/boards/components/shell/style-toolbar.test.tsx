import { STICKY_NAMES } from '@wrapt/board-engine';
import { act, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { fakeUi, itemId, makeBoardStore, type TestItem } from '../../canvas/test-support';
import { colorLabel, CARD_ACCENTS, SHAPE_KINDS } from '../../canvas/style-model';
import { ItemMenu } from './ItemMenu';
import { StyleToolbar } from './StyleToolbar';

// The text formats edit the DOM of the text editor (`RichEditor.test` in canvas/text covers that).
const exec = vi.hoisted(() => vi.fn<(format: string, value?: string) => boolean>(() => true));
vi.mock('../../canvas/text/format', () => ({ execFormat: exec }));

afterEach(() => {
  vi.restoreAllMocks();
  exec.mockClear();
});

function setup(items: TestItem[], options: Parameters<typeof fakeUi>[1] = {}, readOnly = false) {
  const store = makeBoardStore(items);
  const ui = fakeUi(store, options, readOnly);
  store.select([itemId(1)]);
  return { store, ui, ...render(<StyleToolbar ui={ui} />) };
}

const sticky: TestItem = { n: 1, t: 'sticky', x: 100, y: 200, w: 150, h: 150, text: 'idea' };

describe('the style toolbar (BD3 T5)', () => {
  it('shows over the selected sticky, 52 px above its top edge, centred', () => {
    setup([sticky]);
    const toolbar = screen.getByRole('toolbar', { name: 'Item style' });
    expect(toolbar).toHaveStyle({ left: '175px', top: '148px' });
    expect(toolbar).toHaveAttribute('data-bd-ui');
  });

  it('goes below the item when there is no room above it', () => {
    setup([{ ...sticky, y: 10 }]);
    expect(screen.getByRole('toolbar', { name: 'Item style' })).toHaveStyle({ top: '172px' });
  });

  it('shows nothing for a read-only person, no selection or several items', () => {
    const readOnly = setup([sticky], {}, true);
    expect(screen.queryByRole('toolbar', { name: 'Item style' })).toBeNull();
    readOnly.unmount();
    const none = setup([sticky]);
    act(() => {
      none.store.clearSelection();
    });
    expect(screen.queryByRole('toolbar', { name: 'Item style' })).toBeNull();
    none.unmount();
    const many = setup([sticky, { ...sticky, n: 2, x: 400 }]);
    act(() => {
      many.store.select([itemId(1), itemId(2)]);
    });
    expect(screen.queryByRole('toolbar', { name: 'Item style' })).toBeNull();
  });

  it('colours a sticky from the six inline swatches, one undo step each', async () => {
    const { store } = setup([sticky]);
    await userEvent.click(screen.getByRole('button', { name: 'Light green' }));
    expect(store.item(itemId(1))?.s['fill']).toBe('light_green');
    await userEvent.click(screen.getByRole('button', { name: 'Light pink' }));
    expect(store.item(itemId(1))?.s['fill']).toBe('light_pink');
    expect(screen.getByRole('button', { name: 'Light pink' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    store.undo();
    expect(store.item(itemId(1))?.s['fill']).toBe('light_green');
    store.undo();
    expect(store.item(itemId(1))?.s['fill']).toBeUndefined();
  });

  it('offers the sixteen colours by name behind More colours', async () => {
    const { store } = setup([sticky]);
    await userEvent.click(screen.getByRole('button', { name: 'More colours' }));
    const panel = screen.getByRole('group', { name: 'Colours' });
    const names = within(panel)
      .getAllByRole('button')
      .map((button) => button.getAttribute('aria-label'));
    expect(names).toEqual(STICKY_NAMES.map(colorLabel));
    expect(names).toHaveLength(16);
    await userEvent.click(within(panel).getByRole('button', { name: 'Dark blue' }));
    expect(store.item(itemId(1))?.s['fill']).toBe('dark_blue');
    expect(screen.queryByRole('group', { name: 'Colours' })).toBeNull();
  });

  it('sets the text size', async () => {
    const { store } = setup([sticky]);
    await userEvent.click(screen.getByRole('button', { name: 'Text size' }));
    const panel = screen.getByRole('group', { name: 'Text size' });
    expect(within(panel).getByRole('button', { name: '16' })).toBeInTheDocument();
    await userEvent.click(within(panel).getByRole('button', { name: '24' }));
    expect(store.item(itemId(1))?.s['fs']).toBe(24);
  });

  it('changes a shape kind, fill and border', async () => {
    const { store } = setup([{ n: 1, t: 'shape', x: 0, y: 200, w: 160, h: 100, text: 'S' }]);
    await userEvent.click(screen.getByRole('button', { name: 'Shape kind' }));
    const kinds = screen.getByRole('group', { name: 'Shape kind' });
    expect(within(kinds).getAllByRole('button')).toHaveLength(SHAPE_KINDS.length);
    await userEvent.click(within(kinds).getByRole('button', { name: 'Ellipse' }));
    expect(store.item(itemId(1))?.s['shape']).toBe('ellipse');
    await userEvent.click(screen.getByRole('button', { name: 'Fill' }));
    await userEvent.click(
      within(screen.getByRole('group', { name: 'Fill' })).getByRole('button', {
        name: 'Light blue',
      }),
    );
    expect(store.item(itemId(1))?.s['fill']).toBe('light_blue');
    await userEvent.click(screen.getByRole('button', { name: 'Border' }));
    await userEvent.click(
      within(screen.getByRole('group', { name: 'Border' })).getByRole('button', { name: 'Red' }),
    );
    expect(store.item(itemId(1))?.s['stroke']).toBe('red');
    store.undo();
    expect(store.item(itemId(1))?.s['stroke']).toBeUndefined();
    expect(store.item(itemId(1))?.s['fill']).toBe('light_blue');
  });

  it('sets the accent of a card', async () => {
    const { store } = setup([{ n: 1, t: 'card', x: 0, y: 200, w: 220, h: 100, text: 'C' }]);
    expect(screen.queryByRole('button', { name: 'More colours' })).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Card accent' }));
    const panel = screen.getByRole('group', { name: 'Card accent' });
    expect(within(panel).getAllByRole('button')).toHaveLength(CARD_ACCENTS.length);
    await userEvent.click(within(panel).getByRole('button', { name: 'Green' }));
    expect(store.item(itemId(1))?.s['stroke']).toBe('good');
  });

  it('asks for a comment thread on the item with its Comment button', async () => {
    const { ui } = setup([sticky]);
    await userEvent.click(screen.getByRole('button', { name: 'Comment' }));
    expect(ui.commentRequest.get()).toEqual({ point: { x: 100, y: 200 }, itemId: itemId(1) });
  });

  it('has only the link and the menu for an image and for a locked item', () => {
    const image = setup([{ n: 1, t: 'image', x: 0, y: 200, d: { file: 'f1' } }]);
    expect(screen.queryByRole('button', { name: 'Text size' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Copy link to item' })).toBeInTheDocument();
    image.unmount();
    setup([{ ...sticky, lock: true }]);
    expect(screen.queryByRole('button', { name: 'Light green' })).toBeNull();
    expect(screen.getByRole('button', { name: 'More' })).toBeInTheDocument();
  });

  it('has the text format buttons only while the item is edited, and runs the text format', async () => {
    const { ui } = setup([sticky]);
    expect(screen.queryByRole('button', { name: 'Bold' })).toBeNull();
    act(() => {
      ui.startEditing(itemId(1));
    });
    await userEvent.click(screen.getByRole('button', { name: 'Bold' }));
    await userEvent.click(screen.getByRole('button', { name: 'Italic' }));
    await userEvent.click(screen.getByRole('button', { name: 'Strikethrough' }));
    await userEvent.click(screen.getByRole('button', { name: 'Bullet list' }));
    expect(exec.mock.calls.map((call) => call[0])).toEqual(['bold', 'italic', 'strike', 'list']);
  });

  it('applies a link from the link field and refuses an unsafe one', async () => {
    const notify = vi.fn();
    const editor = document.createElement('div');
    editor.setAttribute('data-bd-editor', '');
    editor.setAttribute('contenteditable', 'true');
    document.body.append(editor);
    const { ui } = setup([sticky], { notify });
    act(() => {
      ui.startEditing(itemId(1));
    });
    await userEvent.click(screen.getByRole('button', { name: 'Link' }));
    const field = screen.getByRole('textbox', { name: 'Link address' });
    await userEvent.type(field, 'javascript:alert(1){Enter}');
    expect(notify).toHaveBeenCalled();
    expect(exec).not.toHaveBeenCalled();
    await userEvent.clear(field);
    await userEvent.type(field, 'https://example.com/a{Enter}');
    expect(exec).toHaveBeenCalledWith('link', 'https://example.com/a');
    editor.remove();
  });

  it('copies the link to the item', async () => {
    const writeClipboard = vi.fn(() => Promise.resolve());
    const notify = vi.fn();
    setup([sticky], {
      writeClipboard,
      notify,
      itemLink: (id) => `https://wrapt.example/boards/B-1#${id}`,
    });
    await userEvent.click(screen.getByRole('button', { name: 'Copy link to item' }));
    expect(writeClipboard).toHaveBeenCalledWith(`https://wrapt.example/boards/B-1#${itemId(1)}`);
    expect(notify).toHaveBeenCalledWith('Link copied', expect.stringContaining('#'));
  });

  it('opens the item menu from More and closes it again', async () => {
    const { ui } = setup([sticky]);
    await userEvent.click(screen.getByRole('button', { name: 'More' }));
    expect(ui.menu.get()?.id).toBe(itemId(1));
    await userEvent.click(screen.getByRole('button', { name: 'More' }));
    expect(ui.menu.get()).toBeNull();
  });
});

describe('the item menu (BD3 T5)', () => {
  function menu(items: TestItem[] = [sticky], options: Parameters<typeof fakeUi>[1] = {}) {
    const store = makeBoardStore(items);
    const ui = fakeUi(store, options);
    const view = render(<ItemMenu ui={ui} />);
    act(() => {
      ui.openMenu(itemId(1), { x: 300, y: 200 });
    });
    return { store, ui, ...view };
  }

  it('lists the actions and neither Comment nor Convert to task', () => {
    menu();
    const labels = within(screen.getByRole('menu', { name: 'Item' }))
      .getAllByRole('menuitem')
      .map((entry) => entry.textContent);
    expect(labels).toEqual([
      expect.stringContaining('Edit text'),
      expect.stringContaining('Duplicate'),
      expect.stringContaining('Lock'),
      expect.stringContaining('Copy link to item'),
      expect.stringContaining('Bring to front'),
      expect.stringContaining('Send to back'),
      expect.stringContaining('Delete'),
    ]);
    expect(screen.queryByRole('menuitem', { name: /Comment|Convert to task/ })).toBeNull();
    expect(screen.getByRole('menu', { name: 'Item' })).toHaveStyle({ left: '300px', top: '200px' });
  });

  it('selects the item it opens for', () => {
    const { store } = menu();
    expect(store.selection).toEqual([itemId(1)]);
  });

  it('starts editing the text', async () => {
    const { ui } = menu();
    await userEvent.click(screen.getByRole('menuitem', { name: /Edit text/ }));
    expect(ui.state.get().editingId).toBe(itemId(1));
    expect(ui.menu.get()).toBeNull();
  });

  it('duplicates and selects the copy, one undo step', async () => {
    const { store } = menu();
    await userEvent.click(screen.getByRole('menuitem', { name: /Duplicate/ }));
    expect(store.sortedItems()).toHaveLength(2);
    expect(store.selection).toHaveLength(1);
    expect(store.selection[0]).not.toBe(itemId(1));
    store.undo();
    expect(store.sortedItems()).toHaveLength(1);
  });

  it('locks and unlocks', async () => {
    const { store, ui } = menu();
    await userEvent.click(screen.getByRole('menuitem', { name: /Lock/ }));
    expect(store.item(itemId(1))?.lock).toBe(true);
    act(() => {
      ui.openMenu(itemId(1), { x: 300, y: 200 });
    });
    await userEvent.click(screen.getByRole('menuitem', { name: /Unlock/ }));
    expect(store.item(itemId(1))?.lock).toBe(false);
    store.undo();
    expect(store.item(itemId(1))?.lock).toBe(true);
  });

  it('says Unlock for a locked item, and disables Edit text and Delete', () => {
    menu([{ ...sticky, lock: true }]);
    expect(screen.getByRole('menuitem', { name: /Unlock/ })).toBeEnabled();
    expect(screen.getByRole('menuitem', { name: /Edit text/ })).toBeDisabled();
    expect(screen.getByRole('menuitem', { name: /Delete/ })).toBeDisabled();
  });

  it('copies the link to the item', async () => {
    const writeClipboard = vi.fn(() => Promise.resolve());
    menu([sticky], {
      writeClipboard,
      itemLink: (id) => `https://wrapt.example/boards/B-2#${id}`,
    });
    await userEvent.click(screen.getByRole('menuitem', { name: /Copy link to item/ }));
    expect(writeClipboard).toHaveBeenCalledWith(`https://wrapt.example/boards/B-2#${itemId(1)}`);
  });

  it('brings to the front and sends to the back', async () => {
    const { store, ui } = menu([sticky, { ...sticky, n: 2, x: 400 }, { ...sticky, n: 3, x: 800 }]);
    await userEvent.click(screen.getByRole('menuitem', { name: /Bring to front/ }));
    expect(store.sortedItems().map((item) => item.id)).toEqual([itemId(2), itemId(3), itemId(1)]);
    act(() => {
      ui.openMenu(itemId(1), { x: 300, y: 200 });
    });
    await userEvent.click(screen.getByRole('menuitem', { name: /Send to back/ }));
    expect(store.sortedItems().map((item) => item.id)).toEqual([itemId(1), itemId(2), itemId(3)]);
  });

  it('deletes, and undo brings the item back', async () => {
    const { store } = menu();
    await userEvent.click(screen.getByRole('menuitem', { name: /Delete/ }));
    expect(store.sortedItems()).toHaveLength(0);
    store.undo();
    expect(store.sortedItems()).toHaveLength(1);
  });

  it('moves with the arrow keys and closes on Escape', async () => {
    const { ui } = menu();
    const entries = screen
      .getAllByRole('menuitem')
      .filter((entry) => !entry.hasAttribute('disabled'));
    expect(entries[0]).toHaveFocus();
    await userEvent.keyboard('{ArrowDown}');
    expect(entries[1]).toHaveFocus();
    await userEvent.keyboard('{ArrowUp}{ArrowUp}');
    expect(entries[entries.length - 1]).toHaveFocus();
    await userEvent.keyboard('{Escape}');
    expect(ui.menu.get()).toBeNull();
    expect(screen.queryByRole('menu')).toBeNull();
  });

  it('runs an entry with Enter', async () => {
    const { store } = menu();
    await userEvent.keyboard('{ArrowDown}{Enter}');
    expect(store.sortedItems()).toHaveLength(2);
  });

  it('closes on a click elsewhere', async () => {
    const { ui } = menu();
    await userEvent.click(document.body);
    expect(ui.menu.get()).toBeNull();
  });

  it('never opens for a read-only person, and opens for a file card', () => {
    const store = makeBoardStore([sticky, { n: 2, t: 'file', x: 0, y: 0 }]);
    const readOnly = fakeUi(store, {}, true);
    expect(readOnly.openMenu(itemId(1), { x: 1, y: 1 })).toBe(false);
    const ui = fakeUi(store);
    expect(ui.openMenu(itemId(2), { x: 1, y: 1 })).toBe(true);
    expect(ui.menu.get()).toMatchObject({ id: itemId(2) });
  });
});
