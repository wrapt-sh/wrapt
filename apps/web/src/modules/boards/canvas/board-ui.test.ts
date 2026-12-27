import { createItem, MAX_TEXT_CHARS } from '@wrapt/board-engine';
import { describe, expect, it, vi } from 'vitest';
import { boardImageSize, BOARD_TOOLS, isBoardPayload, type BoardUiOptions } from './board-ui';
import { canUseComments } from './comments/panel-state';
import { fakeUi, itemId, makeBoardStore, pointerAt } from './test-support';

const key = (ui: ReturnType<typeof fakeUi>, k: string, meta = false, shift = false): void => {
  ui.key({ type: 'down', key: k, shift, alt: false, meta });
};

describe('BoardUi tools', () => {
  it('offers every tool and takes the keys of frame, connector and comment', () => {
    expect(BOARD_TOOLS).toEqual([
      'select',
      'hand',
      'sticky',
      'text',
      'shape',
      'card',
      'pen',
      'frame',
      'connector',
      'comment',
    ]);
    const ui = fakeUi();
    key(ui, 'c');
    expect(ui.state.get().tool).toBe('connector');
    key(ui, 'f');
    expect(ui.state.get().tool).toBe('frame');
    key(ui, 'x');
    expect(ui.state.get().tool).toBe('comment');
    ui.setTool('connector');
    expect(ui.state.get().tool).toBe('connector');
    key(ui, 'n');
    expect(ui.state.get().tool).toBe('sticky');
    key(ui, 'h');
    expect(ui.state.get().tool).toBe('hand');
  });

  it('ignores C, F, X and the other tools for a read-only person', () => {
    const ui = fakeUi(makeBoardStore(), {}, true);
    for (const k of ['c', 'f', 'x', 'n']) {
      key(ui, k);
      expect(ui.state.get().tool).toBe('hand');
    }
    ui.setTool('connector');
    ui.setTool('frame');
    expect(ui.state.get().tool).toBe('hand');
  });

  it('opens find on Cmd+F, for an editor and for a viewer', () => {
    const editor = fakeUi();
    expect(editor.find.get()).toBe(false);
    key(editor, 'f', true);
    expect(editor.find.get()).toBe(true);
    const viewer = fakeUi(makeBoardStore(), {}, true);
    key(viewer, 'f', true);
    expect(viewer.find.get()).toBe(true);
    expect(viewer.state.get().tool).toBe('hand');
  });

  it('hands the comment tool click to the comment UI, with the item under it', () => {
    const store = makeBoardStore([{ n: 1, x: 100, y: 100, w: 150, h: 150 }]);
    const ui = fakeUi(store);
    key(ui, 'x');
    ui.pointer(pointerAt('down', { x: 600, y: 600 }));
    ui.pointer(pointerAt('up', { x: 600, y: 600 }));
    expect(ui.commentRequest.get()).toEqual({ point: { x: 600, y: 600 } });
    // A click returns to the select tool, so pick the comment tool again.
    key(ui, 'x');
    ui.pointer(pointerAt('down', { x: 150, y: 150 }));
    ui.pointer(pointerAt('up', { x: 150, y: 150 }));
    expect(ui.commentRequest.get()).toEqual({ point: { x: 150, y: 150 }, itemId: itemId(1) });
  });

  it('creates a sticky at the pointer and enters edit mode, back to select', () => {
    const store = makeBoardStore();
    const ui = fakeUi(store);
    ui.setTool('sticky');
    ui.pointer(pointerAt('down', { x: 400, y: 300 }));
    ui.pointer(pointerAt('up', { x: 400, y: 300 }));
    const [created] = store.sortedItems();
    expect(created?.t).toBe('sticky');
    // Centred on the pointer.
    expect(created?.g.slice(0, 2)).toEqual([325, 225]);
    expect(ui.state.get().editingId).toBe(created?.id);
    expect(ui.state.get().tool).toBe('select');
    expect(store.selection).toEqual([created?.id]);
  });

  it.each([
    ['text', 't'],
    ['shape', 's'],
    ['card', 'k'],
  ] as const)('the %s tool (%s) creates its item and edits it', (type, shortcut) => {
    const store = makeBoardStore();
    const ui = fakeUi(store);
    key(ui, shortcut);
    ui.pointer(pointerAt('down', { x: 500, y: 400 }));
    ui.pointer(pointerAt('up', { x: 500, y: 400 }));
    expect(store.sortedItems().map((i) => i.t)).toEqual([type]);
    expect(ui.state.get().editingId).toBe(store.sortedItems()[0]?.id);
  });

  it('edits the text of an item on double click, and the label of a connector', () => {
    const store = makeBoardStore([
      { n: 1, x: 100, y: 100, w: 150, h: 150, text: 'hello' },
      {
        n: 2,
        t: 'connector',
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        c: { a: { x: 400, y: 400 }, b: { x: 600, y: 400 }, shape: 'straight' },
      },
    ]);
    const ui = fakeUi(store);
    ui.pointer(pointerAt('dblclick', { x: 150, y: 150 }));
    expect(ui.state.get().editingId).toBe(itemId(1));
    ui.stopEditing();
    expect(ui.state.get().editingId).toBeNull();
    ui.pointer(pointerAt('dblclick', { x: 500, y: 400 }));
    expect(ui.state.get().editingId).toBe(itemId(2));
    ui.stopEditing();
    // Empty canvas edits nothing.
    ui.pointer(pointerAt('dblclick', { x: 800, y: 800 }));
    expect(ui.state.get().editingId).toBeNull();
  });

  it('zooms through the controller and toggles the minimap', () => {
    const ui = fakeUi();
    ui.run({ type: 'zoom', mode: 'in' });
    expect(ui.session.store.viewport.zoom).toBe(1.25);
    ui.setZoom(0.5);
    expect(ui.session.store.viewport.zoom).toBeCloseTo(0.5, 10);
    expect(ui.state.get().minimap).toBe(true);
    key(ui, 'm');
    expect(ui.state.get().minimap).toBe(false);
  });

  it('publishes the handles of the selection after a gesture', () => {
    const store = makeBoardStore([{ n: 1, x: 100, y: 100, w: 150, h: 150 }]);
    const ui = fakeUi(store);
    ui.pointer(pointerAt('down', { x: 150, y: 150 }));
    ui.pointer(pointerAt('up', { x: 150, y: 150 }));
    expect(ui.preview.get()?.handles.map((h) => h.kind)).toEqual(
      expect.arrayContaining(['nw', 'se', 'rotate']),
    );
    store.clearSelection();
    ui.refreshIdle();
    expect(ui.preview.get()).toBeNull();
  });
});

describe('BoardUi read-only', () => {
  it('only looks around: hand tool, zoom and the minimap work, nothing writes', () => {
    const store = makeBoardStore([{ n: 1, x: 100, y: 100 }]);
    const ui = fakeUi(store, {}, true);
    expect(ui.state.get()).toMatchObject({ readOnly: true, tool: 'hand' });
    key(ui, 'n');
    ui.setTool('sticky');
    expect(ui.state.get().tool).toBe('hand');
    ui.run({ type: 'select-all' });
    ui.run({ type: 'delete' });
    ui.run({ type: 'duplicate' });
    ui.run({ type: 'nudge', dx: 10, dy: 0 });
    expect(store.sortedItems()).toHaveLength(1);
    expect(store.item(itemId(1))?.g.slice(0, 2)).toEqual([100, 100]);
    ui.run({ type: 'zoom', mode: 'in' });
    expect(store.viewport.zoom).toBe(1.25);
    // A drag pans.
    const panned = store.viewport.x;
    ui.pointer(pointerAt('down', { x: 300, y: 300 }));
    ui.pointer(pointerAt('move', { x: 340, y: 320 }));
    ui.pointer(pointerAt('up', { x: 340, y: 320 }));
    expect(store.viewport.x).toBe(panned + 40);
    expect(store.item(itemId(1))?.g.slice(0, 2)).toEqual([100, 100]);
    ui.pasteText('some text');
    expect(store.sortedItems()).toHaveLength(1);
  });

  it('stays read-only after Escape: no drag, resize or rotate writes', () => {
    const store = makeBoardStore([{ n: 1, x: 100, y: 100, w: 150, h: 150 }]);
    const ui = fakeUi(store, {}, true);
    ui.run({ type: 'select-all' });
    key(ui, 'Escape');
    expect(ui.state.get()).toMatchObject({ readOnly: true, tool: 'hand' });
    const before = store.item(itemId(1))?.g.slice();
    // Move the item, then pull its south-east corner and its rotation handle.
    ui.pointer(pointerAt('down', { x: 175, y: 175 }));
    ui.pointer(pointerAt('move', { x: 260, y: 220 }));
    ui.pointer(pointerAt('up', { x: 260, y: 220 }));
    ui.run({ type: 'select-all' });
    ui.pointer(pointerAt('down', { x: 250, y: 250 }));
    ui.pointer(pointerAt('move', { x: 330, y: 340 }));
    ui.pointer(pointerAt('up', { x: 330, y: 340 }));
    ui.pointer(pointerAt('down', { x: 175, y: 60 }));
    ui.pointer(pointerAt('move', { x: 300, y: 80 }));
    ui.pointer(pointerAt('up', { x: 300, y: 80 }));
    expect(store.item(itemId(1))?.g).toEqual(before);
    expect(ui.state.get().tool).toBe('hand');
    expect(store.canUndo).toBe(false);
  });

  it('becomes editable when the server says so, and back', () => {
    const ui = fakeUi(makeBoardStore(), {}, true);
    ui.setReadOnly(false);
    expect(ui.state.get()).toMatchObject({ readOnly: false, tool: 'select' });
    key(ui, 'n');
    expect(ui.state.get().tool).toBe('sticky');
    ui.setReadOnly(true);
    expect(ui.state.get()).toMatchObject({ readOnly: true, tool: 'hand', editingId: null });
  });
});

describe('BoardUi commenter (ADR-0101)', () => {
  // The document is read-only for a commenter; the comment permission comes from the role.
  const commenter = (items: Parameters<typeof makeBoardStore>[0] = []) => {
    const store = makeBoardStore(items);
    const ui = fakeUi(store, {}, true);
    ui.setCanComment(canUseComments('commenter'));
    return { store, ui };
  };

  it('starts a thread on an empty point and on an item with the Comment tool', () => {
    const { store, ui } = commenter([{ n: 1, x: 100, y: 100, w: 150, h: 150 }]);
    key(ui, 'x');
    expect(ui.state.get()).toMatchObject({ readOnly: true, tool: 'comment' });
    ui.pointer(pointerAt('down', { x: 600, y: 600 }));
    ui.pointer(pointerAt('up', { x: 600, y: 600 }));
    expect(ui.commentRequest.get()).toEqual({ point: { x: 600, y: 600 } });
    // The tool hands over to select after a click; a commenter goes back to the hand tool.
    expect(ui.state.get().tool).toBe('hand');
    ui.setTool('comment');
    ui.pointer(pointerAt('down', { x: 150, y: 150 }));
    ui.pointer(pointerAt('up', { x: 150, y: 150 }));
    expect(ui.commentRequest.get()).toEqual({ point: { x: 150, y: 150 }, itemId: itemId(1) });
    expect(store.canUndo).toBe(false);
  });

  it('still cannot create a sticky or use any other tool', () => {
    const { store, ui } = commenter([{ n: 1, x: 100, y: 100, w: 150, h: 150 }]);
    key(ui, 'n');
    expect(ui.state.get().tool).toBe('hand');
    ui.setTool('sticky');
    expect(ui.state.get().tool).toBe('hand');
    ui.pointer(pointerAt('down', { x: 400, y: 300 }));
    ui.pointer(pointerAt('up', { x: 400, y: 300 }));
    ui.run({ type: 'select-all' });
    ui.run({ type: 'delete' });
    ui.run({ type: 'duplicate' });
    expect(store.sortedItems()).toHaveLength(1);
    expect(store.canUndo).toBe(false);
    // Escape out of the comment tool does not leave a commenter on the select tool.
    key(ui, 'x');
    key(ui, 'Escape');
    expect(ui.state.get().tool).toBe('hand');
  });

  it('opens the item menu for a commenter, and not for a viewer', () => {
    const { ui } = commenter([{ n: 1, x: 100, y: 100, w: 150, h: 150 }]);
    expect(ui.openMenu(itemId(1), { x: 10, y: 10 })).toBe(true);
    const viewer = fakeUi(makeBoardStore([{ n: 1, x: 0, y: 0 }]), {}, true);
    viewer.setCanComment(canUseComments('viewer'));
    expect(viewer.openMenu(itemId(1), { x: 10, y: 10 })).toBe(false);
    viewer.setTool('comment');
    expect(viewer.state.get().tool).toBe('hand');
  });

  it('takes the Comment tool away when the permission goes', () => {
    const { ui } = commenter();
    ui.setTool('comment');
    ui.setCanComment(false);
    expect(ui.state.get()).toMatchObject({ tool: 'hand', canComment: false });
  });
});

describe('BoardUi clipboard and images', () => {
  it('pastes plain text as a text item at the pointer, selected', () => {
    const store = makeBoardStore();
    const ui = fakeUi(store);
    ui.pasteText('Remember the milk', { x: 400, y: 300 });
    const [item] = store.sortedItems();
    expect(item).toMatchObject({ t: 'text', text: 'Remember the milk' });
    expect(item?.g.slice(0, 2)).toEqual([300, 280]);
    expect(store.selection).toEqual([item?.id]);
  });

  it('cuts the text to the limit', () => {
    const store = makeBoardStore();
    const ui = fakeUi(store);
    ui.pasteText('x'.repeat(MAX_TEXT_CHARS + 50), { x: 0, y: 0 });
    expect(store.sortedItems()[0]?.text).toHaveLength(MAX_TEXT_CHARS);
  });

  it('copies the selection to the clipboard and pastes it back as new items', async () => {
    const written: string[] = [];
    const options: BoardUiOptions = {
      writeClipboard: (text) => {
        written.push(text);
        return Promise.resolve();
      },
    };
    const store = makeBoardStore([{ n: 1, x: 100, y: 100, text: 'alpha' }]);
    const ui = fakeUi(store, options);
    ui.run({ type: 'select-all' });
    ui.run({ type: 'copy' });
    await vi.waitFor(() => {
      expect(written).toHaveLength(1);
    });
    expect(isBoardPayload(written[0] ?? '')).toBe(true);
    ui.pasteText(written[0] ?? '', { x: 600, y: 400 });
    expect(store.sortedItems()).toHaveLength(2);
    const pasted = store.sortedItems().find((i) => i.id !== itemId(1));
    expect(pasted?.text).toBe('alpha');
    // The pasted copy is selected and sits around the pointer.
    expect(store.selection).toEqual([pasted?.id]);
    expect(pasted?.g[0]).toBeGreaterThan(500);
  });

  it('puts an uploaded image on the board at a natural size, at most 480 wide', async () => {
    const store = makeBoardStore();
    const upload = vi.fn(() => Promise.resolve({ id: 'file-1', name: 'plan.png' }));
    const ui = fakeUi(store, {
      upload,
      imageSize: () => Promise.resolve({ width: 1200, height: 600 }),
    });
    const file = new File(['x'], 'plan.png', { type: 'image/png' });
    const id = await ui.addImage(file, { x: 500, y: 300 });
    expect(upload).toHaveBeenCalledWith(file, 'image');
    const image = store.item(id ?? '');
    expect(image).toMatchObject({
      t: 'image',
      d: { file: 'file-1', name: 'plan.png', alt: 'plan.png' },
    });
    expect(image?.g.slice(0, 4)).toEqual([260, 180, 480, 240]);
    expect(store.selection).toEqual([id]);
  });

  it('tells the person when the upload fails and adds nothing', async () => {
    const notify = vi.fn();
    const store = makeBoardStore();
    const ui = fakeUi(store, {
      upload: () => Promise.reject(new Error('The upload failed (500). Try again.')),
      imageSize: () => Promise.resolve({ width: 10, height: 10 }),
      notify,
    });
    expect(await ui.addImage(new File(['x'], 'a.png', { type: 'image/png' }))).toBeUndefined();
    expect(notify).toHaveBeenCalledWith(
      'Could not add the image',
      'The upload failed (500). Try again.',
    );
    expect(store.sortedItems()).toHaveLength(0);
  });

  it('keeps an image off a read-only board', async () => {
    const upload = vi.fn(() => Promise.resolve({ id: 'f', name: 'n' }));
    const ui = fakeUi(makeBoardStore(), { upload }, true);
    expect(await ui.addImage(new File(['x'], 'a.png', { type: 'image/png' }))).toBeUndefined();
    expect(upload).not.toHaveBeenCalled();
  });

  it('sizes images: natural, capped at 480 wide, never tiny, a default when unknown', () => {
    expect(boardImageSize({ width: 200, height: 100 })).toEqual({ width: 200, height: 100 });
    expect(boardImageSize({ width: 960, height: 480 })).toEqual({ width: 480, height: 240 });
    expect(boardImageSize({ width: 10, height: 10 })).toEqual({ width: 40, height: 40 });
    expect(boardImageSize({ width: 0, height: 0 })).toEqual({ width: 240, height: 160 });
  });

  it('recognises a board payload', () => {
    expect(isBoardPayload('{"format":"harness-board","version":1,"items":[]}')).toBe(true);
    expect(isBoardPayload('{"format":"workplace-board","version":1,"items":[]}')).toBe(true);
    expect(isBoardPayload('{"format":"other"}')).toBe(false);
    expect(isBoardPayload('plain text')).toBe(false);
    expect(isBoardPayload('{not json')).toBe(false);
  });

  it('createItem is the engine call the tools use (a sticky exists after it)', () => {
    const store = makeBoardStore();
    expect(createItem(store, 'sticky', { x: 0, y: 0 })).toBeDefined();
  });
});
