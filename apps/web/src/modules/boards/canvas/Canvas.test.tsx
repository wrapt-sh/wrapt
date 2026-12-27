import { removeItems, screenToWorld } from '@wrapt/board-engine';
import { act, fireEvent, render } from '@testing-library/react';
import { createPortal } from 'react-dom';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Transaction } from 'yjs';
import type { BoardUi, BoardUiOptions } from './board-ui';
import { Canvas } from './Canvas';
import { boardBindings } from './shortcuts';
import { fakeUi, itemId, makeBoardStore, type TestItem } from './test-support';
import { BoardUiContext } from './ui-hooks';

/*
 * The canvas in jsdom (BD3 T3): the viewport maths with a fake bounding box (1000 by 600 at the
 * origin), culling, canvas mode, gestures through the tool controller.
 */

beforeAll(() => {
  // jsdom may lack PointerEvent; the canvas reads clientX, clientY, pointerId and button.
  if (typeof window.PointerEvent === 'undefined') {
    class TestPointerEvent extends MouseEvent {
      pointerId: number;
      pointerType: string;
      constructor(type: string, init: PointerEventInit = {}) {
        super(type, init);
        this.pointerId = init.pointerId ?? 1;
        this.pointerType = init.pointerType ?? 'mouse';
      }
    }
    Object.defineProperty(window, 'PointerEvent', { value: TestPointerEvent });
  }
});

beforeEach(() => {
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({
    x: 0,
    y: 0,
    left: 0,
    top: 0,
    right: 1000,
    bottom: 600,
    width: 1000,
    height: 600,
    toJSON: () => ({}),
  });
  // No 2D context in jsdom: the canvas-mode painter and the minimap simply do not paint.
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(() => null);
});
afterEach(() => {
  vi.restoreAllMocks();
});

function mount(items: readonly TestItem[] = [], readOnly = false, options: BoardUiOptions = {}) {
  const store = makeBoardStore(items);
  const ui: BoardUi = fakeUi(store, options, readOnly);
  const view = render(
    <BoardUiContext value={ui}>
      <Canvas ui={ui} />
    </BoardUiContext>,
  );
  const canvas = view.container.querySelector<HTMLElement>('#bd-cv');
  const world = view.container.querySelector<HTMLElement>('#bd-world');
  if (!canvas || !world) throw new Error('canvas missing');
  return { store, ui, canvas, world, ...view };
}

const down = (el: HTMLElement, x: number, y: number, id = 1): void => {
  fireEvent.pointerDown(el, {
    clientX: x,
    clientY: y,
    button: 0,
    pointerId: id,
    pointerType: 'mouse',
  });
};
const move = (el: HTMLElement, x: number, y: number, id = 1): void => {
  fireEvent.pointerMove(el, {
    clientX: x,
    clientY: y,
    button: 0,
    pointerId: id,
    pointerType: 'mouse',
  });
};
const up = (el: HTMLElement, x: number, y: number, id = 1): void => {
  fireEvent.pointerUp(el, {
    clientX: x,
    clientY: y,
    button: 0,
    pointerId: id,
    pointerType: 'mouse',
  });
};
const mounted = (container: HTMLElement): string[] =>
  [...container.querySelectorAll('[data-bi]')].map((e) => e.getAttribute('data-bi') ?? '');

describe('canvas viewport (BD3 T3)', () => {
  it('carries the viewport as one translate3d and scale on the world layer', () => {
    const { store, world, canvas } = mount();
    act(() => {
      store.setViewport({ x: 30, y: 20, zoom: 2 });
    });
    expect(world.style.transform).toBe('translate3d(30px, 20px, 0) scale(2)');
    expect(canvas.style.backgroundPosition).toBe('30px 20px');
    expect(canvas.style.backgroundSize).toBe('48px 48px');
  });

  it('zooms about the cursor with Cmd or Ctrl and the wheel (a trackpad pinch is the same)', () => {
    const { store, canvas } = mount();
    const before = screenToWorld(store.viewport, { x: 400, y: 300 });
    fireEvent.wheel(canvas, { clientX: 400, clientY: 300, deltaY: -100, ctrlKey: true });
    expect(store.viewport.zoom).toBeGreaterThan(1);
    const after = screenToWorld(store.viewport, { x: 400, y: 300 });
    expect(after.x).toBeCloseTo(before.x, 6);
    expect(after.y).toBeCloseTo(before.y, 6);
    fireEvent.wheel(canvas, { clientX: 400, clientY: 300, deltaY: 300, metaKey: true });
    expect(store.viewport.zoom).toBeLessThan(Math.E);
  });

  it('pans with a plain wheel or trackpad scroll', () => {
    const { store, canvas } = mount();
    fireEvent.wheel(canvas, { clientX: 400, clientY: 300, deltaX: 20, deltaY: 50 });
    expect(store.viewport).toMatchObject({ x: -20, y: -50, zoom: 1 });
  });

  it('pans with Space held and a drag, and does not select or move anything', () => {
    const { store, canvas, ui } = mount([{ n: 1, x: 100, y: 100 }]);
    fireEvent.keyDown(document.body, { key: ' ' });
    down(canvas, 150, 150);
    move(canvas, 210, 180);
    up(canvas, 210, 180);
    expect(store.viewport).toMatchObject({ x: 60, y: 30 });
    expect(store.selection).toEqual([]);
    expect(store.item(itemId(1))?.g.slice(0, 2)).toEqual([100, 100]);
    fireEvent.keyUp(document.body, { key: ' ' });
    expect(ui.session.controller.panning).toBe(false);
  });

  it('pans with the hand tool', () => {
    const { store, canvas, ui } = mount();
    act(() => {
      ui.setTool('hand');
    });
    down(canvas, 300, 300);
    move(canvas, 280, 340);
    up(canvas, 280, 340);
    expect(store.viewport).toMatchObject({ x: -20, y: 40 });
  });

  it('zooms by a two-finger pinch about the middle of the fingers', () => {
    const { store, canvas } = mount();
    down(canvas, 400, 300, 1);
    down(canvas, 600, 300, 2);
    move(canvas, 800, 300, 2);
    expect(store.viewport.zoom).toBeCloseTo(2, 6);
    // The point that was between the fingers (world x 500) is between them now (screen x 600).
    const middle = screenToWorld(store.viewport, { x: 600, y: 300 });
    expect(middle.x).toBeCloseTo(500, 6);
    up(canvas, 800, 300, 2);
    up(canvas, 400, 300, 1);
    expect(store.selection).toEqual([]);
  });
});

describe('culling and canvas mode (BD3 T3)', () => {
  it('mounts only the items that intersect the viewport and follows a pan', () => {
    const { store, container } = mount([
      { n: 1, x: 100, y: 100 },
      { n: 2, x: 5000, y: 5000 },
    ]);
    expect(mounted(container)).toEqual([itemId(1)]);
    act(() => {
      store.setViewport({ x: -4900, y: -4900, zoom: 1 });
    });
    expect(mounted(container)).toEqual([itemId(2)]);
  });

  it('draws one canvas instead of items above 400 items in view, and double click returns to DOM mode', () => {
    const items: TestItem[] = Array.from({ length: 401 }, (_, i) => ({
      n: i + 1,
      x: (i % 40) * 24,
      y: Math.floor(i / 40) * 24,
      w: 20,
      h: 20,
    }));
    const { canvas, container } = mount(items);
    expect(canvas.dataset['mode']).toBe('canvas');
    expect(container.querySelector('[data-slot="lod-canvas"]')).not.toBeNull();
    expect(mounted(container)).toEqual([]);
    fireEvent.doubleClick(canvas, { clientX: 100, clientY: 100 });
    expect(canvas.dataset['mode']).toBe('dom');
    expect(container.querySelector('[data-slot="lod-canvas"]')).toBeNull();
    expect(mounted(container).length).toBeGreaterThan(0);
  });

  it('switches to canvas mode below 30% zoom and back by double click', () => {
    const { store, canvas } = mount([{ n: 1, x: 100, y: 100 }]);
    expect(canvas.dataset['mode']).toBe('dom');
    act(() => {
      store.setViewport({ x: 0, y: 0, zoom: 0.2 });
    });
    expect(canvas.dataset['mode']).toBe('canvas');
    fireEvent.doubleClick(canvas, { clientX: 300, clientY: 200 });
    expect(store.viewport.zoom).toBeCloseTo(1, 10);
    expect(canvas.dataset['mode']).toBe('dom');
  });

  it('ends editing when the edited item leaves the DOM, so the shortcuts work again', () => {
    const { store, ui } = mount([{ n: 1, x: 100, y: 100 }]);
    act(() => {
      ui.startEditing(itemId(1));
    });
    expect(ui.state.get().editingId).toBe(itemId(1));
    expect(boardBindings(ui).every((binding) => binding.when?.() === false)).toBe(true);
    act(() => {
      store.setViewport({ x: 0, y: 0, zoom: 0.2 });
    });
    expect(ui.state.get().editingId).toBeNull();
    expect(boardBindings(ui).every((binding) => binding.when?.() === true)).toBe(true);
  });

  it('ends editing when the edited item is deleted', () => {
    const { store, ui } = mount([{ n: 1, x: 100, y: 100 }]);
    act(() => {
      ui.startEditing(itemId(1));
    });
    act(() => {
      removeItems(store, [itemId(1)], { frameChildren: 'delete' });
    });
    expect(ui.state.get().editingId).toBeNull();
  });
});

describe('gestures (BD3 T3)', () => {
  it('writes nothing to the document while a card is dragged, and one step on release', () => {
    const { store, canvas, container } = mount([{ n: 1, x: 100, y: 100, w: 150, h: 150 }]);
    const writes: number[] = [];
    store.doc.on('afterTransaction', (t: Transaction) => {
      if (t.changed.size > 0) writes.push(t.changed.size);
    });
    down(canvas, 150, 150);
    for (let step = 1; step <= 6; step += 1) move(canvas, 150 + step * 30, 150 + step * 10);
    expect(writes).toEqual([]);
    expect(store.item(itemId(1))?.g[0]).toBe(100);
    // The card follows the pointer on screen through the engine's ghost.
    const card = container.querySelector<HTMLElement>(`[data-bi="${itemId(1)}"]`);
    expect(card?.style.left).not.toBe('100px');
    up(canvas, 330, 210);
    expect(writes).toHaveLength(1);
    expect(store.item(itemId(1))?.g[0]).not.toBe(100);
    expect(store.undo()).toBe(true);
    expect(store.item(itemId(1))?.g.slice(0, 2)).toEqual([100, 100]);
  });

  it('draws the marquee while dragging on empty canvas and selects what it touches', () => {
    const { store, canvas, container } = mount([
      { n: 1, x: 100, y: 100 },
      { n: 2, x: 700, y: 400 },
    ]);
    down(canvas, 50, 50);
    move(canvas, 300, 300);
    expect(container.querySelector('[data-slot="marquee"]')).not.toBeNull();
    up(canvas, 300, 300);
    expect(container.querySelector('[data-slot="marquee"]')).toBeNull();
    expect(store.selection).toEqual([itemId(1)]);
  });

  it('shows resize and rotate handles around a selected item', () => {
    const { canvas, container } = mount([{ n: 1, x: 100, y: 100, w: 150, h: 150 }]);
    expect(container.querySelectorAll('[data-slot="handle"]')).toHaveLength(0);
    down(canvas, 150, 150);
    up(canvas, 150, 150);
    const handles = [...container.querySelectorAll('[data-slot="handle"]')].map((h) =>
      h.getAttribute('data-handle'),
    );
    expect(handles).toHaveLength(9);
    expect(handles).toContain('rotate');
    expect(handles).toContain('se');
  });

  it('resizes by a drag of a corner handle and rotates by the rotate handle', () => {
    const { store, canvas } = mount([{ n: 1, x: 100, y: 100, w: 150, h: 150 }]);
    down(canvas, 150, 150);
    up(canvas, 150, 150);
    // The south-east corner is at (250, 250).
    down(canvas, 250, 250);
    move(canvas, 300, 320);
    up(canvas, 300, 320);
    const g = store.item(itemId(1))?.g;
    expect(g?.[2]).toBeGreaterThan(150);
    expect(g?.[3]).toBeGreaterThan(150);
    // The rotate handle sits 24 px above the top edge, centred.
    const [x, y, w] = store.item(itemId(1))?.g ?? [0, 0, 0];
    down(canvas, x + w / 2, y - 24);
    move(canvas, x + w / 2 + 80, y - 10);
    up(canvas, x + w / 2 + 80, y - 10);
    expect(store.item(itemId(1))?.g[4]).not.toBe(0);
  });

  it('creates an item with the sticky tool at the pointer and leaves it in edit mode', () => {
    const { store, canvas, ui, container } = mount();
    act(() => {
      ui.setTool('sticky');
    });
    expect(canvas.dataset['tool']).toBe('sticky');
    down(canvas, 400, 300);
    up(canvas, 400, 300);
    expect(store.sortedItems()).toHaveLength(1);
    expect(container.querySelectorAll('.bi-sticky')).toHaveLength(1);
    expect(ui.state.get().editingId).toBe(store.sortedItems()[0]?.id);
    expect(canvas.dataset['tool']).toBe('select');
  });
});

describe('paste and drop (BD3 T4)', () => {
  const clipboard = (text: string, files: File[] = []) => ({
    clipboardData: { files, getData: (type: string) => (type === 'text/plain' ? text : '') },
  });

  it('pastes text as a text item', () => {
    const { store, container } = mount();
    fireEvent.paste(document.body, clipboard('Remember the milk'));
    expect(store.sortedItems()).toHaveLength(1);
    expect(store.sortedItems()[0]).toMatchObject({ t: 'text', text: 'Remember the milk' });
    expect(container.querySelectorAll('.bi-text')).toHaveLength(1);
  });

  it('pastes an image through the upload and shows it', async () => {
    const upload = vi.fn(() => Promise.resolve({ id: 'file-9', name: 'plan.png' }));
    const { store, container } = mount([], false, {
      upload,
      imageSize: () => Promise.resolve({ width: 300, height: 200 }),
    });
    const file = new File(['x'], 'plan.png', { type: 'image/png' });
    fireEvent.paste(document.body, clipboard('', [file]));
    await vi.waitFor(() => {
      expect(store.sortedItems()).toHaveLength(1);
    });
    expect(upload).toHaveBeenCalledWith(file, 'image');
    expect(store.sortedItems()[0]).toMatchObject({ t: 'image', d: { file: 'file-9' } });
    await vi.waitFor(() => {
      expect(container.querySelector('img')?.getAttribute('src')).toBe(
        '/api/v1/files/file-9/content',
      );
    });
  });

  it('pastes a file that is not an image as a file card, uploaded as an attachment', async () => {
    const upload = vi.fn(() => Promise.resolve({ id: 'file-7', name: 'plan.pdf' }));
    const { store, container } = mount([], false, { upload });
    const file = new File(['pdf'], 'plan.pdf', { type: 'application/pdf' });
    fireEvent.paste(document.body, clipboard('', [file]));
    await vi.waitFor(() => {
      expect(store.sortedItems()).toHaveLength(1);
    });
    expect(upload).toHaveBeenCalledWith(file, 'attachment');
    expect(store.sortedItems()[0]).toMatchObject({
      t: 'file',
      d: { file: 'file-7', name: 'plan.pdf', size: 3, mime: 'application/pdf' },
    });
    expect(container.querySelectorAll('.bi-file')).toHaveLength(1);
  });

  it('pastes a link as an embed card and asks for its preview once', async () => {
    const linkPreview = vi.fn(() =>
      Promise.resolve({
        url: 'https://docs.example/a',
        title: 'Rollout',
        site: 'Example Docs',
        status: 'loaded' as const,
      }),
    );
    const { store, container } = mount([], false, { linkPreview });
    fireEvent.paste(document.body, clipboard('https://docs.example/a'));
    expect(store.sortedItems()[0]).toMatchObject({
      t: 'embed',
      d: { url: 'https://docs.example/a' },
    });
    expect(linkPreview).toHaveBeenCalledTimes(1);
    await vi.waitFor(() => {
      expect(container.querySelector('.bi-embed .bi-ct')?.textContent).toBe('Rollout');
    });
  });

  it('keeps the keys of a text field to the field', () => {
    const { store } = mount();
    const field = document.createElement('input');
    document.body.append(field);
    fireEvent.paste(field, clipboard('typed into a field'));
    expect(store.sortedItems()).toHaveLength(0);
    field.remove();
  });

  it('puts dropped files on the board: a PDF as a file card, a PNG as an image', async () => {
    const upload = vi.fn((file: File) =>
      Promise.resolve({ id: `id-${file.name}`, name: file.name }),
    );
    const { store, canvas } = mount([], false, {
      upload,
      imageSize: () => Promise.resolve({ width: 100, height: 60 }),
    });
    const pdf = new File(['pdf'], 'plan.pdf', { type: 'application/pdf' });
    const png = new File(['x'], 'shot.png', { type: 'image/png' });
    fireEvent.drop(canvas, { dataTransfer: { files: [pdf, png], types: ['Files'] } });
    await vi.waitFor(() => {
      expect(store.sortedItems()).toHaveLength(2);
    });
    const types = store.sortedItems().map((item) => item.t);
    expect(types.sort()).toEqual(['file', 'image']);
    expect(upload).toHaveBeenCalledWith(pdf, 'attachment');
    expect(upload).toHaveBeenCalledWith(png, 'image');
  });

  it('ignores a paste on a read-only board', () => {
    const { store } = mount([], true);
    fireEvent.paste(document.body, clipboard('nope'));
    expect(store.sortedItems()).toHaveLength(0);
  });

  it('leaves the pointer events of a portaled dialog alone (no capture, no tool)', () => {
    const capture = vi.fn();
    Object.defineProperty(HTMLElement.prototype, 'setPointerCapture', {
      value: capture,
      configurable: true,
    });
    const store = makeBoardStore([]);
    const ui: BoardUi = fakeUi(store, {}, false);
    const pointer = vi.spyOn(ui, 'pointer');
    render(
      <BoardUiContext value={ui}>
        <Canvas
          ui={ui}
          overlay={createPortal(<button type="button">Save version</button>, document.body)}
        />
      </BoardUiContext>,
    );
    const button = document.body.querySelector<HTMLElement>('body > button');
    if (!button) throw new Error('portal missing');
    down(button, 10, 10);
    Reflect.deleteProperty(HTMLElement.prototype, 'setPointerCapture');
    expect(capture).not.toHaveBeenCalled();
    expect(pointer).not.toHaveBeenCalled();
  });
});
