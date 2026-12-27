import {
  panBy,
  screenToWorld,
  setZoomAround,
  zoomAround,
  type Point,
  type PointerInput,
} from '@wrapt/board-engine';
import {
  memo,
  useEffect,
  useLayoutEffect,
  useRef,
  type DragEvent,
  type MouseEvent,
  type PointerEvent,
  type ReactNode,
} from 'react';
import type { BoardUi } from './board-ui';
import { ItemLayer } from './ItemLayer';
import { LodCanvas } from './LodCanvas';
import { Overlay } from './Overlay';
import { useStoreChange } from './store-hooks';
import { useBoardUiState, useTagFilter } from './ui-hooks';
import { computeVisible } from './visible';

/** Grid spacing of the dotted background (mockup `.bd-cv`), in world units. */
const GRID = 24;
/** Elements inside the canvas that handle their own pointer events (dock, zoom, minimap, ...). */
export const UI_SELECTOR = '[data-bd-ui]';
/** The text editor of an item: the browser owns its pointer events (caret, selection, drag). */
const EDITOR_SELECTOR = '[data-bd-editor]';
const KEYBOARD_TARGET =
  'input, textarea, select, button, a[href], [contenteditable]:not([contenteditable="false"])';

/**
 * React bubbles events of a portaled dialog or menu up its React parents, which include the canvas
 * (the overlay slot is inside it), though the DOM target is outside. Such events are not the
 * canvas's: a pointer capture on them would retarget the dialog's own click to the canvas.
 */
function outsideCanvas(event: { currentTarget: Element; target: EventTarget }): boolean {
  return !event.currentTarget.contains(event.target as Node);
}

/** Pointer capture keeps a drag going outside the canvas; jsdom has none, and a lost pointer throws. */
function capture(element: HTMLElement, pointerId: number, on: boolean): void {
  try {
    if (on) element.setPointerCapture(pointerId);
    else if (element.hasPointerCapture(pointerId)) element.releasePointerCapture(pointerId);
  } catch {
    // No capture available: the drag still works inside the canvas.
  }
}

/** The item layer renders again only when the set of mounted ids changes (not at every pan frame). */
const MemoItemLayer = memo(
  ItemLayer,
  (a, b) =>
    a.ui === b.ui && a.ids.length === b.ids.length && a.ids.every((id, i) => id === b.ids[i]),
);

/** The zoom a double click on the canvas-mode board goes to: back to DOM mode. */
export function zoomOutOfCanvasMode(zoom: number): number {
  return zoom < 1 ? 1 : zoom * 2;
}

type PointerLike = MouseEvent;

interface Pinch {
  distance: number;
  centre: Point;
}

/**
 * The board canvas (mockup `.bd-cv`): the dotted background, the world layer that carries the
 * viewport as one `translate3d` and `scale`, the items of the viewport (culled by the engine's
 * index) or the canvas-mode painter, the gesture preview and the host's chrome as children.
 *
 * Input is converted to world coordinates and handed to the engine's tool controller through
 * `BoardUi`; a drag never writes to the document (the controller commits once, on release). Pan:
 * Space held, the hand tool, the middle button, a trackpad scroll; zoom: Cmd or Ctrl with the
 * wheel, a trackpad pinch (the browser sends it as Ctrl and wheel) and a two-finger touch pinch.
 */
export function Canvas({
  ui,
  overlay,
  describedBy,
  children,
}: {
  ui: BoardUi;
  /** Floating UI above the items (the style toolbar and the item menu of T5). */
  overlay?: ReactNode;
  /** The id of the element that says how to use the canvas with a keyboard or a screen reader. */
  describedBy?: string;
  /** The chrome inside the canvas: dock, zoom control, minimap, the empty row. */
  children?: ReactNode;
}) {
  const store = ui.session.store;
  const { size, tool, editingId } = useBoardUiState(ui);
  const tags = useTagFilter(ui);
  const cvRef = useRef<HTMLDivElement>(null);
  const worldRef = useRef<HTMLDivElement>(null);
  const pointers = useRef(new Map<number, Point>());
  const pinch = useRef<Pinch | null>(null);

  // The component renders when the document or the viewport changes; what it shows follows.
  useStoreChange(store, 'doc');
  useStoreChange(store, 'viewport');
  const visible = computeVisible(store, size);
  const viewport = store.viewport;

  // An editor that leaves the DOM (canvas mode, culled, deleted) takes the editing with it: a
  // stale `editingId` would keep the board's shortcuts off.
  const editorMounted = editingId !== null && visible.ids.includes(editingId);
  useEffect(() => {
    if (editingId !== null && !editorMounted) ui.stopEditing();
  }, [editingId, editorMounted, ui]);

  // The viewport is applied to the DOM here, not through React state: one transform for every item.
  useLayoutEffect(() => {
    const world = worldRef.current;
    const cv = cvRef.current;
    if (!world || !cv) return;
    world.style.transform = `translate3d(${String(viewport.x)}px, ${String(viewport.y)}px, 0) scale(${String(viewport.zoom)})`;
    cv.style.backgroundPosition = `${String(viewport.x)}px ${String(viewport.y)}px`;
    cv.style.backgroundSize = `${String(GRID * viewport.zoom)}px ${String(GRID * viewport.zoom)}px`;
  }, [viewport.x, viewport.y, viewport.zoom]);

  // The canvas size follows its box.
  useLayoutEffect(() => {
    const cv = cvRef.current;
    if (!cv) return;
    const measure = (): void => {
      const box = cv.getBoundingClientRect();
      if (box.width > 0 && box.height > 0) ui.setSize({ width: box.width, height: box.height });
    };
    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(measure);
    observer.observe(cv);
    return () => {
      observer.disconnect();
    };
  }, [ui]);

  // The handles of the selection follow the selection and the document between gestures.
  useEffect(
    () =>
      store.subscribe(() => {
        ui.refreshIdle();
      }),
    [store, ui],
  );

  // The cursor of the tool.
  useEffect(() => {
    ui.setCursorHandler((cursor) => {
      const cv = cvRef.current;
      if (cv && cv.style.cursor !== cursor) cv.style.cursor = cursor;
    });
    return () => {
      ui.setCursorHandler(undefined);
    };
  }, [ui]);

  const input = (event: PointerLike, type: PointerInput['type']): PointerInput => {
    const box = cvRef.current?.getBoundingClientRect();
    const screen = { x: event.clientX - (box?.left ?? 0), y: event.clientY - (box?.top ?? 0) };
    return {
      type,
      world: screenToWorld(store.viewport, screen),
      screen,
      shift: event.shiftKey,
      alt: event.altKey,
      meta: event.ctrlKey || event.metaKey,
      button: event.button,
      time: event.timeStamp,
    };
  };

  const screenPoint = (event: { clientX: number; clientY: number }): Point => {
    const box = cvRef.current?.getBoundingClientRect();
    return { x: event.clientX - (box?.left ?? 0), y: event.clientY - (box?.top ?? 0) };
  };

  const startPinch = (): void => {
    const [a, b] = Array.from(pointers.current.values());
    if (!a || !b) return;
    // A gesture the first finger began is dropped; the pinch owns the two fingers.
    ui.run({ type: 'escape' });
    pinch.current = {
      distance: Math.hypot(a.x - b.x, a.y - b.y),
      centre: { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 },
    };
  };

  const movePinch = (): void => {
    const [a, b] = Array.from(pointers.current.values());
    const last = pinch.current;
    if (!a || !b || !last) return;
    const distance = Math.hypot(a.x - b.x, a.y - b.y);
    const centre = { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 };
    if (last.distance > 0 && distance > 0) {
      // The world point between the fingers stays between them, and follows them as they move.
      const zoomed = zoomAround(store.viewport, last.centre, distance / last.distance);
      store.setViewport(panBy(zoomed, centre.x - last.centre.x, centre.y - last.centre.y));
    }
    pinch.current = { distance, centre };
  };

  const onPointerDown = (event: PointerEvent<HTMLDivElement>): void => {
    if (outsideCanvas(event)) return;
    if ((event.target as Element).closest(`${UI_SELECTOR}, ${EDITOR_SELECTOR}`)) return;
    if (event.pointerType === 'mouse' && event.button !== 0 && event.button !== 1) return;
    cvRef.current?.focus({ preventScroll: true });
    capture(event.currentTarget, event.pointerId, true);
    pointers.current.set(event.pointerId, screenPoint(event));
    if (pointers.current.size === 2) {
      startPinch();
      return;
    }
    if (pointers.current.size > 2) return;
    if (event.button === 1) event.preventDefault();
    ui.pointer(input(event, 'down'));
  };

  const onPointerMove = (event: PointerEvent<HTMLDivElement>): void => {
    if (outsideCanvas(event)) return;
    if (pointers.current.has(event.pointerId)) {
      pointers.current.set(event.pointerId, screenPoint(event));
    }
    if (pinch.current) {
      movePinch();
      return;
    }
    if (pointers.current.size > 1) return;
    ui.pointer(input(event, 'move'));
  };

  const endPointer = (event: PointerEvent<HTMLDivElement>): void => {
    if (outsideCanvas(event)) return;
    if (!pointers.current.delete(event.pointerId)) return;
    capture(event.currentTarget, event.pointerId, false);
    if (pinch.current) {
      if (pointers.current.size < 2) pinch.current = null;
      return;
    }
    ui.pointer(input(event, 'up'));
  };

  const cancelPointer = (event: PointerEvent<HTMLDivElement>): void => {
    if (!pointers.current.delete(event.pointerId)) return;
    capture(event.currentTarget, event.pointerId, false);
    if (pinch.current) {
      if (pointers.current.size < 2) pinch.current = null;
      return;
    }
    ui.run({ type: 'escape' });
  };

  const onDoubleClick = (event: MouseEvent<HTMLDivElement>): void => {
    if (outsideCanvas(event)) return;
    if ((event.target as Element).closest(`${UI_SELECTOR}, ${EDITOR_SELECTOR}`)) return;
    if (visible.canvas) {
      // In canvas mode a double click zooms in until the board is drawn as DOM again.
      const at = screenPoint(event);
      store.setViewport(
        setZoomAround(store.viewport, at, zoomOutOfCanvasMode(store.viewport.zoom)),
      );
      return;
    }
    ui.pointer({ ...input(event, 'dblclick'), button: 0 });
  };

  // Wheel needs `preventDefault`, which a passive React listener cannot do.
  useEffect(() => {
    const cv = cvRef.current;
    if (!cv) return;
    const onWheel = (event: WheelEvent): void => {
      if ((event.target as Element).closest(UI_SELECTOR)) return;
      event.preventDefault();
      const box = cv.getBoundingClientRect();
      const scale = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? box.height : 1;
      ui.wheel({
        screen: { x: event.clientX - box.left, y: event.clientY - box.top },
        deltaX: event.deltaX * scale,
        deltaY: event.deltaY * scale,
        meta: event.ctrlKey || event.metaKey,
      });
    };
    cv.addEventListener('wheel', onWheel, { passive: false });
    return () => {
      cv.removeEventListener('wheel', onWheel);
    };
  }, [ui]);

  // Space held pans (the shell's registry sees key downs only, and this needs the release).
  useEffect(() => {
    const cv = cvRef.current;
    const usable = (event: KeyboardEvent): boolean => {
      const target = event.target;
      if (!(target instanceof Element)) return true;
      if (target.closest(KEYBOARD_TARGET)) return false;
      return target === document.body || (cv?.contains(target) ?? false);
    };
    const onDown = (event: KeyboardEvent): void => {
      if (event.key !== ' ' || event.metaKey || event.ctrlKey || event.altKey || !usable(event)) {
        return;
      }
      event.preventDefault();
      if (!event.repeat) ui.run({ type: 'pan-hold', down: true });
    };
    const release = (): void => {
      ui.run({ type: 'pan-hold', down: false });
    };
    const onUp = (event: KeyboardEvent): void => {
      if (event.key === ' ') release();
    };
    document.addEventListener('keydown', onDown);
    document.addEventListener('keyup', onUp);
    window.addEventListener('blur', release);
    return () => {
      document.removeEventListener('keydown', onDown);
      document.removeEventListener('keyup', onUp);
      window.removeEventListener('blur', release);
    };
  }, [ui]);

  // Pasted text, images and files, and dropped files (the clipboard events go to the focused page).
  useEffect(() => {
    const onPaste = (event: ClipboardEvent): void => {
      const target = event.target;
      if (target instanceof Element && target.closest(KEYBOARD_TARGET)) return;
      const data = event.clipboardData;
      if (!data) return;
      const files = Array.from(data.files);
      const image = files.find((file) => file.type.startsWith('image/'));
      if (image) {
        event.preventDefault();
        void ui.addImage(image);
        return;
      }
      // Any other file becomes a file card.
      const file = files[0];
      if (file) {
        event.preventDefault();
        void ui.addFile(file);
        return;
      }
      const text = data.getData('text/plain');
      if (text !== '') {
        event.preventDefault();
        ui.pasteText(text);
      }
    };
    document.addEventListener('paste', onPaste);
    return () => {
      document.removeEventListener('paste', onPaste);
    };
  }, [ui]);

  const onContextMenu = (event: MouseEvent<HTMLDivElement>): void => {
    const target = event.target as Element;
    if (target.closest(UI_SELECTOR) || target.closest(EDITOR_SELECTOR)) return;
    const id = target.closest<HTMLElement>('[data-bi]')?.dataset['bi'];
    if (id === undefined) return;
    // The item menu replaces the browser's; where it does not apply the browser's stays.
    const at = screenPoint(event);
    if (ui.openMenu(id, at)) event.preventDefault();
  };

  const onDragOver = (event: DragEvent<HTMLDivElement>): void => {
    if (Array.from(event.dataTransfer.types).includes('Files')) event.preventDefault();
  };

  const onDrop = (event: DragEvent<HTMLDivElement>): void => {
    const files = Array.from(event.dataTransfer.files);
    if (files.length === 0) return;
    event.preventDefault();
    // Pictures become images, any other file a file card, where the files were dropped.
    const at = screenToWorld(store.viewport, screenPoint(event));
    ui.addFiles(files, Number.isFinite(at.x) && Number.isFinite(at.y) ? at : undefined);
  };

  return (
    <div
      ref={cvRef}
      id="bd-cv"
      role="application"
      aria-label="Board canvas"
      aria-describedby={describedBy}
      data-slot="board-canvas"
      data-tool={tool}
      data-mode={visible.canvas ? 'canvas' : 'dom'}
      // eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- the canvas is one keyboard surface (tools, nudging, zoom), so it takes focus
      tabIndex={0}
      className="bd-cv relative min-w-0 flex-1 touch-none overflow-hidden bg-bg bg-[radial-gradient(circle,var(--line-2)_1px,transparent_1.4px)] bg-size-[24px_24px] outline-none"
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={endPointer}
      onPointerCancel={cancelPointer}
      onDoubleClick={onDoubleClick}
      onContextMenu={onContextMenu}
      onPointerLeave={() => {
        ui.pointerLeft();
      }}
      onDragOver={onDragOver}
      onDrop={onDrop}
    >
      {visible.canvas && <LodCanvas store={store} size={size} tags={tags} />}
      <div
        ref={worldRef}
        id="bd-world"
        data-slot="board-world"
        className="bd-world absolute top-0 left-0 h-0 w-0 origin-top-left will-change-transform"
      >
        {!visible.canvas && <MemoItemLayer ui={ui} ids={visible.ids} />}
      </div>
      <Overlay ui={ui} />
      <div
        data-slot="board-overlay"
        className="bd-over pointer-events-none absolute inset-0 z-20 [&>*]:pointer-events-auto"
      >
        {overlay}
      </div>
      {children}
    </div>
  );
}
