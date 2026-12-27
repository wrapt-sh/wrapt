import { normalizeCells } from '@wrapt/board-engine';
import { act, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { BoardUiOptions } from '../../canvas/board-ui';
import { FindBar } from '../../canvas/find/FindBar';
import { EmbedDialog } from '../../canvas/items/EmbedDialog';
import { fakeUi, itemId, makeBoardStore, type TestItem } from '../../canvas/test-support';
import { Dock } from './Dock';
import { ItemMenu } from './ItemMenu';
import { StyleToolbar } from './StyleToolbar';

afterEach(() => {
  vi.restoreAllMocks();
});

describe('the dock with the V1 tools (BD7a)', () => {
  it('lists Pen, Table, Embed link and File after Card, with the keys in the titles', () => {
    render(<Dock ui={fakeUi()} />);
    const names = screen.getAllByRole('button').map((b) => b.getAttribute('aria-label'));
    expect(names.slice(5, 11)).toEqual(['Card', 'Pen', 'Table', 'Embed link', 'File', 'Frame']);
    expect(screen.getByRole('button', { name: 'Pen' })).toHaveAttribute('title', 'Pen (P)');
    expect(screen.getByRole('button', { name: 'Table' })).toHaveAttribute('title', 'Table (B)');
    expect(screen.getByRole('button', { name: 'Embed link' })).toHaveAttribute(
      'title',
      'Embed link (E)',
    );
    expect(screen.getByRole('button', { name: 'File' })).toHaveAttribute('title', 'File (U)');
  });

  it('marks the pen with its key, as the mockup does', () => {
    render(<Dock ui={fakeUi()} />);
    expect(within(screen.getByRole('button', { name: 'Pen' })).getByText('P')).toBeInTheDocument();
    expect(within(screen.getByRole('button', { name: 'Table' })).queryByText('B')).toBeNull();
  });

  it('selects the pen, and the placing tools, with a click', async () => {
    const ui = fakeUi();
    render(<Dock ui={ui} />);
    await userEvent.click(screen.getByRole('button', { name: 'Pen' }));
    expect(ui.state.get().tool).toBe('pen');
    expect(screen.getByRole('button', { name: 'Pen' })).toHaveAttribute('aria-pressed', 'true');
    await userEvent.click(screen.getByRole('button', { name: 'Table' }));
    expect(ui.placing()).toBe('table');
    expect(screen.getByRole('button', { name: 'Table' })).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByRole('button', { name: 'Pen' })).toHaveAttribute('aria-pressed', 'false');
    await userEvent.click(screen.getByRole('button', { name: 'Embed link' }));
    expect(ui.placing()).toBe('embed');
    await userEvent.click(screen.getByRole('button', { name: 'File' }));
    expect(ui.placing()).toBe('file');
  });

  it('disables the V1 tools for a read-only person', () => {
    render(<Dock ui={fakeUi(makeBoardStore(), {}, true)} />);
    for (const name of ['Pen', 'Table', 'Embed link', 'File']) {
      expect(screen.getByRole('button', { name })).toBeDisabled();
    }
  });
});

function toolbar(items: TestItem[], options: BoardUiOptions = {}) {
  const store = makeBoardStore(items);
  const ui = fakeUi(store, options);
  store.select([itemId(1)]);
  render(<StyleToolbar ui={ui} />);
  return { store, ui };
}

const TAGGED: TestItem = { n: 1, t: 'sticky', x: 100, y: 200, w: 150, h: 150, text: 'idea' };

describe('the style toolbar for the V1 kinds (BD7a)', () => {
  it('sets the colour and width of a stroke, and the pen keeps them', async () => {
    const stroke: TestItem = {
      n: 1,
      t: 'stroke',
      x: 0,
      y: 200,
      w: 100,
      h: 50,
      d: { pts: [0, 0, 100, 50], bw: 100, bh: 50 },
    };
    const { store, ui } = toolbar([stroke]);
    await userEvent.click(screen.getByRole('button', { name: 'Blue' }));
    expect(store.item(itemId(1))?.s['color']).toBe('#3b6fd8');
    expect(ui.session.controller.penStyle.color).toBe('#3b6fd8');
    await userEvent.click(screen.getByRole('button', { name: 'Line width' }));
    await userEvent.click(
      within(screen.getByRole('group', { name: 'Line width' })).getByRole('button', { name: '6' }),
    );
    expect(store.item(itemId(1))?.s['width']).toBe(6);
    expect(ui.session.controller.penStyle.width).toBe(6);
    expect(store.undo()).toBe(true);
    expect(store.item(itemId(1))?.s['width']).toBeUndefined();
  });

  it('turns the header row of a table on and off', async () => {
    const { store } = toolbar([
      { n: 1, t: 'table', x: 0, y: 200, w: 300, h: 100, d: { cells: [['a'], ['b']] } },
    ]);
    const button = screen.getByRole('button', { name: 'Header row' });
    expect(button).toHaveAttribute('aria-pressed', 'true');
    await userEvent.click(button);
    expect(store.item(itemId(1))?.s['header']).toBe(false);
    expect(screen.getByRole('button', { name: 'Header row' })).toHaveAttribute(
      'aria-pressed',
      'false',
    );
  });

  it('offers every shape kind, the new ones included', async () => {
    const { store } = toolbar([{ n: 1, t: 'shape', x: 0, y: 200, w: 160, h: 100, text: 'S' }]);
    await userEvent.click(screen.getByRole('button', { name: 'Shape kind' }));
    const kinds = within(screen.getByRole('group', { name: 'Shape kind' }));
    for (const name of ['Hexagon', 'Star', 'Cylinder', 'Arrow', 'Callout', 'Process', 'Document']) {
      expect(kinds.getByRole('button', { name })).toBeInTheDocument();
    }
    await userEvent.click(kinds.getByRole('button', { name: 'Star' }));
    expect(store.item(itemId(1))?.s['shape']).toBe('star');
  });

  it('writes the tags of an item from the tag editor, one undo step each', async () => {
    const { store } = toolbar([TAGGED]);
    await userEvent.click(screen.getByRole('button', { name: 'Tags' }));
    const field = screen.getByRole('textbox', { name: 'Add a tag' });
    expect(field).toHaveFocus();
    expect(field).toHaveAttribute('maxlength', '48');
    await userEvent.type(field, ' design {Enter}');
    expect(store.item(itemId(1))?.d['tags']).toEqual(['design']);
    await userEvent.type(screen.getByRole('textbox', { name: 'Add a tag' }), 'ship,');
    expect(store.item(itemId(1))?.d['tags']).toEqual(['design', 'ship']);
    expect(screen.getByText('ship')).toBeInTheDocument();
    expect(store.undo()).toBe(true);
    expect(store.item(itemId(1))?.d['tags']).toEqual(['design']);
  });

  it('ignores a repeat and an empty tag, and stops at 10', async () => {
    const tags = Array.from({ length: 9 }, (_, n) => `t${String(n)}`);
    const { store } = toolbar([{ ...TAGGED, d: { tags } }]);
    await userEvent.click(screen.getByRole('button', { name: 'Tags' }));
    const field = () => screen.getByRole('textbox', { name: 'Add a tag' });
    await userEvent.type(field(), 'T3{Enter}');
    await userEvent.type(field(), '   {Enter}');
    expect(store.item(itemId(1))?.d['tags']).toEqual(tags);
    await userEvent.type(field(), 'tenth{Enter}');
    expect(store.item(itemId(1))?.d['tags']).toHaveLength(10);
    await userEvent.type(field(), 'eleventh{Enter}');
    expect(store.item(itemId(1))?.d['tags']).toHaveLength(10);
  });

  it('removes a tag with its button or Backspace, and drops the key with the last one', async () => {
    const { store } = toolbar([{ ...TAGGED, d: { tags: ['a', 'b', 'c'] } }]);
    await userEvent.click(screen.getByRole('button', { name: 'Tags' }));
    await userEvent.click(screen.getByRole('button', { name: 'Remove tag b' }));
    expect(store.item(itemId(1))?.d['tags']).toEqual(['a', 'c']);
    await userEvent.type(screen.getByRole('textbox', { name: 'Add a tag' }), '{Backspace}');
    expect(store.item(itemId(1))?.d['tags']).toEqual(['a']);
    await userEvent.click(screen.getByRole('button', { name: 'Remove tag a' }));
    expect(store.item(itemId(1))?.d['tags']).toBeUndefined();
  });

  it('has the tag editor for the other kinds too', () => {
    toolbar([{ n: 1, t: 'file', x: 0, y: 200, w: 300, h: 72, d: { name: 'a.pdf' } }]);
    expect(screen.getByRole('button', { name: 'Tags' })).toBeInTheDocument();
  });

  it('hides the tag editor of a locked item', () => {
    toolbar([{ ...TAGGED, lock: true }]);
    expect(screen.queryByRole('button', { name: 'Tags' })).toBeNull();
  });
});

describe('the item menu for the V1 kinds (BD7a)', () => {
  function menu(items: TestItem[], options: BoardUiOptions = {}) {
    const store = makeBoardStore(items);
    const ui = fakeUi(store, options);
    render(<ItemMenu ui={ui} />);
    act(() => {
      ui.openMenu(itemId(1), { x: 300, y: 200 });
    });
    return { store, ui };
  }
  const labels = (): (string | null)[] =>
    within(screen.getByRole('menu', { name: 'Item' }))
      .getAllByRole('menuitem')
      .map((entry) => entry.textContent);

  const table: TestItem = {
    n: 1,
    t: 'table',
    x: 0,
    y: 0,
    w: 300,
    h: 120,
    d: {
      cells: [
        ['a', 'b', 'c'],
        ['', '', ''],
        ['', '', ''],
      ],
    },
  };

  it('adds and removes rows and columns of a table', async () => {
    const { store } = menu([table]);
    expect(labels().slice(0, 4)).toEqual([
      'Add row below',
      'Add column right',
      'Remove last row',
      'Remove last column',
    ]);
    await userEvent.click(screen.getByRole('menuitem', { name: 'Add row below' }));
    expect(normalizeCells(store.item(itemId(1))?.d['cells'])).toHaveLength(4);
    expect(store.item(itemId(1))?.g[3]).toBe(160);
    expect(screen.queryByRole('menu', { name: 'Item' })).toBeNull();
  });

  it('removes the last column, and disables removing the last row of a one-row table', async () => {
    const first = menu([table]);
    await userEvent.click(screen.getByRole('menuitem', { name: 'Remove last column' }));
    expect(normalizeCells(first.store.item(itemId(1))?.d['cells'])[0]).toEqual(['a', 'b']);
    first.ui.closeMenu();
    menu([{ ...table, d: { cells: [['a', 'b']] } }]);
    expect(screen.getByRole('menuitem', { name: 'Remove last row' })).toBeDisabled();
  });

  it('opens the link of an embed, and loads or refreshes its preview once per click', async () => {
    const openUrl = vi.fn();
    const linkPreview = vi.fn(() =>
      Promise.resolve({
        url: 'https://docs.example/a',
        title: 'Rollout',
        site: 'Example Docs',
        status: 'loaded' as const,
      }),
    );
    const { store, ui } = menu(
      [{ n: 1, t: 'embed', x: 0, y: 0, w: 300, h: 74, d: { url: 'https://docs.example/a' } }],
      { openUrl, linkPreview },
    );
    expect(labels().slice(0, 3)).toEqual(['Open link', 'Load preview', 'Edit URL']);
    expect(linkPreview).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('menuitem', { name: 'Open link' }));
    expect(openUrl).toHaveBeenCalledWith('https://docs.example/a');
    act(() => {
      ui.openMenu(itemId(1), { x: 300, y: 200 });
    });
    await userEvent.click(screen.getByRole('menuitem', { name: 'Load preview' }));
    expect(linkPreview).toHaveBeenCalledTimes(1);
    await vi.waitFor(() => {
      expect(store.item(itemId(1))?.d['title']).toBe('Rollout');
    });
    act(() => {
      ui.openMenu(itemId(1), { x: 300, y: 200 });
    });
    expect(screen.getByRole('menuitem', { name: 'Refresh preview' })).toBeEnabled();
    await userEvent.click(screen.getByRole('menuitem', { name: 'Refresh preview' }));
    expect(linkPreview).toHaveBeenCalledTimes(2);
  });

  it('shows Load preview on an agent-made card too, disabled only without a link', () => {
    menu([{ n: 1, t: 'embed', x: 0, y: 0, d: { url: 'https://docs.example/a' } }], {
      linkPreview: vi.fn(),
    });
    expect(screen.getByRole('menuitem', { name: 'Load preview' })).toBeEnabled();
  });

  it('disables Load preview and Open link for a card without a link', () => {
    menu([{ n: 1, t: 'embed', x: 0, y: 0, d: {} }], { linkPreview: vi.fn() });
    expect(screen.getByRole('menuitem', { name: 'Load preview' })).toBeDisabled();
    expect(screen.getByRole('menuitem', { name: 'Open link' })).toBeDisabled();
  });

  it('opens the link dialog on Edit URL', async () => {
    const { ui } = menu([{ n: 1, t: 'embed', x: 0, y: 0, d: { url: 'https://docs.example/a' } }]);
    await userEvent.click(screen.getByRole('menuitem', { name: 'Edit URL' }));
    expect(ui.embedDialog.get()).toEqual({
      mode: 'edit',
      id: itemId(1),
      url: 'https://docs.example/a',
    });
  });

  it('offers a file card a download through the files service', async () => {
    const openUrl = vi.fn();
    menu([{ n: 1, t: 'file', x: 0, y: 0, d: { file: 'file-1', name: 'v1.pdf' } }], { openUrl });
    expect(labels().slice(0, 2)).toEqual(['Download', 'Replace file']);
    await userEvent.click(screen.getByRole('menuitem', { name: 'Download' }));
    expect(openUrl).toHaveBeenCalledWith('/api/v1/files/file-1/content');
  });

  it('replaces the file of a card from the menu', async () => {
    const next = new File(['abc'], 'v2.pdf', { type: 'application/pdf' });
    const upload = vi.fn(() => Promise.resolve({ id: 'file-2', name: 'v2.pdf' }));
    const file: TestItem = { n: 1, t: 'file', x: 0, y: 0, d: { file: 'file-1', name: 'v1.pdf' } };
    const { store } = menu([file], { upload, pickFile: () => Promise.resolve(next) });
    await userEvent.click(screen.getByRole('menuitem', { name: 'Replace file' }));
    await vi.waitFor(() => {
      expect(store.item(itemId(1))?.d['file']).toBe('file-2');
    });
    expect(upload).toHaveBeenCalledWith(next, 'attachment');
  });

  it('has only the common entries for a stroke', () => {
    menu([{ n: 1, t: 'stroke', x: 0, y: 0, d: { pts: [0, 0, 5, 5], bw: 5, bh: 5 } }]);
    expect(labels()[0]).toContain('Edit text');
  });
});

describe('the find bar tag filter (BD7a)', () => {
  function board() {
    return makeBoardStore([
      { n: 1, x: 0, y: 0, text: 'one', d: { tags: ['design', 'ship'] } },
      { n: 2, x: 400, y: 0, text: 'two', d: { tags: ['ship'] } },
      { n: 3, x: 800, y: 0, text: 'three' },
    ]);
  }
  function open() {
    const ui = fakeUi(board());
    render(
      <>
        <div data-slot="board-canvas" tabIndex={-1} />
        <FindBar ui={ui} />
      </>,
    );
    act(() => {
      ui.find.set(true);
    });
    return ui;
  }

  it('lists the tags of the board, the most used first, as chips', () => {
    open();
    const chips = within(screen.getByRole('search', { name: 'Find on board' }))
      .getAllByRole('button')
      .map((button) => button.textContent)
      .filter((text) => text === 'ship' || text === 'design');
    expect(chips).toEqual(['ship', 'design']);
  });

  it('filters by the chips you press and clears them', async () => {
    const ui = open();
    await userEvent.click(screen.getByRole('button', { name: 'design' }));
    expect(ui.tagFilter.get()).toEqual(['design']);
    expect(screen.getByRole('button', { name: 'design' })).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByRole('button', { name: 'ship' })).toHaveAttribute('aria-pressed', 'false');
    await userEvent.click(screen.getByRole('button', { name: 'ship' }));
    expect(ui.tagFilter.get()).toEqual(['design', 'ship']);
    await userEvent.click(screen.getByRole('button', { name: 'ship' }));
    expect(ui.tagFilter.get()).toEqual(['design']);
    await userEvent.click(screen.getByRole('button', { name: 'Clear' }));
    expect(ui.tagFilter.get()).toEqual([]);
    expect(screen.queryByRole('button', { name: 'Clear' })).toBeNull();
  });

  it('drops the filter when the bar closes', async () => {
    const ui = open();
    await userEvent.click(screen.getByRole('button', { name: 'ship' }));
    await userEvent.click(screen.getByRole('button', { name: 'Close find' }));
    expect(ui.tagFilter.get()).toEqual([]);
    expect(ui.find.get()).toBe(false);
  });

  it('shows the bar, with the chosen chip, for a filter that arrives from the URL', () => {
    const ui = fakeUi(board());
    render(<FindBar ui={ui} />);
    expect(screen.queryByRole('search', { name: 'Find on board' })).toBeNull();
    act(() => {
      ui.setTagFilter(['ship', 'unused']);
    });
    expect(screen.getByRole('search', { name: 'Find on board' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'ship' })).toHaveAttribute('aria-pressed', 'true');
    // A tag from the URL that no item carries is still listed, so the filter can be switched off.
    expect(screen.getByRole('button', { name: 'unused' })).toHaveAttribute('aria-pressed', 'true');
  });

  it('says so when the board has no tags', () => {
    const ui = fakeUi(makeBoardStore([{ n: 1, x: 0, y: 0 }]));
    render(<FindBar ui={ui} />);
    act(() => {
      ui.find.set(true);
    });
    expect(screen.getByText('No tags on this board yet')).toBeInTheDocument();
  });
});

describe('the embed link dialog (BD7a)', () => {
  function dialog(options: BoardUiOptions = {}) {
    const store = makeBoardStore();
    const ui = fakeUi(store, options);
    render(
      <>
        <div data-slot="board-canvas" tabIndex={-1} />
        <EmbedDialog ui={ui} />
      </>,
    );
    return { store, ui };
  }

  it('is closed until the Embed link tool or Edit URL opens it', () => {
    dialog();
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('adds the card at the click and asks for its preview once, then closes', async () => {
    const linkPreview = vi.fn(() =>
      Promise.resolve({ url: 'https://docs.example/a', status: 'unavailable' as const }),
    );
    const { store, ui } = dialog({ linkPreview, notify: vi.fn() });
    act(() => {
      ui.embedDialog.set({ mode: 'new', at: { x: 400, y: 300 } });
    });
    const form = screen.getByRole('dialog', { name: 'Embed link' });
    expect(form).toHaveAttribute('data-bd-ui');
    expect(screen.getByRole('button', { name: 'Add' })).toBeDisabled();
    await userEvent.type(
      within(form).getByRole('textbox', { name: 'Paste a link to embed' }),
      'https://docs.example/a',
    );
    await userEvent.click(screen.getByRole('button', { name: 'Add' }));
    expect(store.sortedItems()).toHaveLength(1);
    expect(store.sortedItems()[0]).toMatchObject({
      t: 'embed',
      d: { url: 'https://docs.example/a' },
    });
    expect(linkPreview).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(ui.embedDialog.get()).toBeNull();
  });

  it('refuses a link that is not http or https and stays open for a correction', async () => {
    const notify = vi.fn();
    const linkPreview = vi.fn();
    const { store, ui } = dialog({ linkPreview, notify });
    act(() => {
      ui.embedDialog.set({ mode: 'new', at: { x: 0, y: 0 } });
    });
    await userEvent.type(screen.getByRole('textbox'), 'ftp://files.example/a{Enter}');
    expect(notify).toHaveBeenCalledWith('Only http and https links can be embedded');
    expect(store.sortedItems()).toHaveLength(0);
    expect(linkPreview).not.toHaveBeenCalled();
    expect(screen.getByRole('dialog')).toBeInTheDocument();
  });

  it('edits the link of a card without asking for a preview', async () => {
    const linkPreview = vi.fn();
    const store = makeBoardStore([
      {
        n: 1,
        t: 'embed',
        x: 0,
        y: 0,
        w: 300,
        h: 150,
        d: { url: 'https://docs.example/a', title: 'Old' },
      },
    ]);
    const ui = fakeUi(store, { linkPreview });
    render(<EmbedDialog ui={ui} />);
    act(() => {
      ui.embedDialog.set({ mode: 'edit', id: itemId(1), url: 'https://docs.example/a' });
    });
    const field = screen.getByRole('textbox', { name: 'Link URL' });
    expect(field).toHaveValue('https://docs.example/a');
    await userEvent.clear(field);
    await userEvent.type(field, 'https://docs.example/b');
    await userEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(store.item(itemId(1))?.d).toEqual({ url: 'https://docs.example/b' });
    expect(linkPreview).not.toHaveBeenCalled();
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('closes on Escape and on Cancel, adding nothing', async () => {
    const { store, ui } = dialog();
    act(() => {
      ui.embedDialog.set({ mode: 'new', at: { x: 0, y: 0 } });
    });
    await userEvent.type(screen.getByRole('textbox'), 'https://docs.example/a{Escape}');
    expect(screen.queryByRole('dialog')).toBeNull();
    act(() => {
      ui.embedDialog.set({ mode: 'new', at: { x: 0, y: 0 } });
    });
    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(store.sortedItems()).toHaveLength(0);
  });
});
