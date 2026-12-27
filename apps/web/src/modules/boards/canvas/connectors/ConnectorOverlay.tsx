import {
  addWaypoint,
  anchorOnRect,
  connectionDots,
  connectorLabel,
  getMeta,
  MAX_TEXT_CHARS,
  moveWaypoint,
  removeWaypoint,
  resolveConnectorItem,
  resolveWorldRect,
  screenToWorld,
  setConnectorLabel,
  snapWaypoint,
  worldToScreen,
  type BoardItem,
  type ConcreteSide,
  type Guide,
  type Point,
  type PointerInput,
  type Viewport,
  type WorldRect,
} from '@wrapt/board-engine';
import {
  useEffect,
  useRef,
  useState,
  type CSSProperties,
  type PointerEvent as ReactPointerEvent,
} from 'react';
import type { BoardUi } from '../board-ui';
import { useStoreChange } from '../store-hooks';
import { useBoardUiState, usePreview } from '../ui-hooks';
import { insertionIndex, waypointsOf } from './connector-ui';

/*
 * The screen-space part of connectors (above the items, never in the document):
 *  - the route preview of a connector being drawn or re-attached, and the item it would attach to;
 *  - the connection dots of a selected item (dragging one starts the connector tool from there);
 *  - the bend handles of a selected connector: a handle on its longest segment adds a waypoint when
 *    dragged, each waypoint drags, and double-clicks or alt-clicks away (the engine's `addWaypoint`,
 *    `moveWaypoint` and `removeWaypoint`, one undo step per gesture). A dragged bend snaps to the
 *    other bends and the end anchors, and to the grid when the board's grid is on;
 *  - the label editor, over the label chip.
 * The end handles of a connector are the engine's (`end-a`, `end-b`): the select tool drags them
 * and the shared overlay draws them.
 */

const SIDE_NAMES: Readonly<Record<ConcreteSide, string>> = {
  t: 'top',
  r: 'right',
  b: 'bottom',
  l: 'left',
};
const DOT = 12;
const BEND = 11;
/** Screen px a press on the add-bend handle must move before it becomes a waypoint. */
const BEND_DRAG = 3;

interface Gesture {
  kind: 'bend' | 'add';
  id: string;
  /** The waypoint that moves (for `add`, the index the new one takes). */
  index: number;
  base: readonly Point[];
  startScreen: Point;
  /** The waypoints as dragged so far; null until an `add` has moved. */
  points: Point[] | null;
  /** The snapped point the dragged waypoint ends on. */
  last: Point | null;
}

function capture(element: HTMLElement, pointerId: number, on: boolean): void {
  try {
    if (on) element.setPointerCapture(pointerId);
    else if (element.hasPointerCapture(pointerId)) element.releasePointerCapture(pointerId);
  } catch {
    // No capture (jsdom, a lost pointer): the gesture still works inside the canvas.
  }
}

/** The screen box of a world rectangle (rotated about its centre, as the item is). */
function boxStyle(rect: WorldRect, zoom: number, origin: Point): CSSProperties {
  return {
    left: origin.x,
    top: origin.y,
    width: rect.w * zoom,
    height: rect.h * zoom,
    ...(rect.r % 360 === 0 ? {} : { transform: `rotate(${String(rect.r)}deg)` }),
  };
}

/** A snap guide line, from world coordinates to the overlay's screen box. */
function guideStyle(guide: Guide, viewport: Viewport): CSSProperties {
  const from = worldToScreen(
    viewport,
    guide.axis === 'x' ? { x: guide.pos, y: guide.from } : { x: guide.from, y: guide.pos },
  );
  const length = (guide.to - guide.from) * viewport.zoom;
  return guide.axis === 'x'
    ? { left: from.x, top: from.y, width: 1, height: length }
    : { left: from.x, top: from.y, width: length, height: 1 };
}

function longestSegmentMiddle(points: readonly Point[]): Point | undefined {
  let best: Point | undefined;
  let bestLength = -1;
  for (let i = 0; i < points.length - 1; i += 1) {
    const a = points[i];
    const b = points[i + 1];
    if (!a || !b) continue;
    const length = Math.hypot(b.x - a.x, b.y - a.y);
    if (length > bestLength) {
      bestLength = length;
      best = { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 };
    }
  }
  return best;
}

interface BendGeometry {
  waypoints: readonly Point[];
  /** The route through those waypoints. */
  route: readonly Point[];
  /** Where the add-bend handle sits: the middle of the longest segment. */
  addAt: Point | undefined;
}

/** The route of a connector bent through `waypoints`, for the handles and the drag preview. */
function bendGeometry(
  item: BoardItem,
  waypoints: readonly Point[],
  items: ReadonlyMap<string, BoardItem>,
): BendGeometry {
  const patched: BoardItem = {
    ...item,
    c: { ...item.c, wp: waypoints.map((point) => [point.x, point.y]) },
  };
  const route = resolveConnectorItem(patched, items)?.points ?? [];
  return { waypoints, route, addAt: longestSegmentMiddle(route) };
}

function LabelEditor({ ui, item }: { ui: BoardUi; item: BoardItem }) {
  const store = ui.session.store;
  const ref = useRef<HTMLInputElement>(null);
  const finished = useRef(false);
  useEffect(() => {
    ref.current?.focus({ preventScroll: true });
    ref.current?.select();
  }, []);
  const resolved = resolveConnectorItem(item, store.items());
  if (!resolved) return null;
  const at = worldToScreen(store.viewport, resolved.labelPoint);
  const finish = (value: string | null): void => {
    if (finished.current) return;
    finished.current = true;
    store.gestureEnd();
    if (value !== null && value !== connectorLabel(item)) setConnectorLabel(store, item.id, value);
    ui.stopEditing();
  };
  return (
    <input
      ref={ref}
      data-bd-editor=""
      data-slot="connector-label-editor"
      aria-label="Connector label"
      defaultValue={connectorLabel(item)}
      maxLength={MAX_TEXT_CHARS}
      onKeyDown={(event) => {
        if (event.key === 'Enter') {
          event.preventDefault();
          finish(event.currentTarget.value);
        } else if (event.key === 'Escape') {
          event.preventDefault();
          event.stopPropagation();
          finish(null);
        }
      }}
      onBlur={(event) => {
        finish(event.currentTarget.value);
      }}
      className="absolute h-7 w-36 -translate-x-1/2 -translate-y-1/2 rounded-md border border-accent bg-surface px-2 text-center text-[12px] font-medium text-fg-2 shadow-md outline-none"
      style={{ left: at.x, top: at.y, pointerEvents: 'auto' }}
    />
  );
}

export function ConnectorOverlay({ ui }: { ui: BoardUi }) {
  const store = ui.session.store;
  useStoreChange(store, 'doc');
  useStoreChange(store, 'selection');
  useStoreChange(store, 'viewport');
  const { readOnly, tool, editingId } = useBoardUiState(ui);
  const preview = usePreview(ui);
  const rootRef = useRef<HTMLDivElement>(null);
  const gesture = useRef<Gesture | null>(null);
  const connecting = useRef(false);
  const [dragging, setDragging] = useState<readonly Point[] | null>(null);
  const [guides, setGuides] = useState<readonly Guide[]>([]);
  const [connectingNow, setConnectingNow] = useState(false);
  const viewport = store.viewport;
  const items = store.items();

  const screenOf = (event: { clientX: number; clientY: number }): Point => {
    const box = rootRef.current?.getBoundingClientRect();
    return { x: event.clientX - (box?.left ?? 0), y: event.clientY - (box?.top ?? 0) };
  };
  const worldOf = (event: { clientX: number; clientY: number }): Point =>
    screenToWorld(store.viewport, screenOf(event));
  const inputOf = (
    type: PointerInput['type'],
    event: ReactPointerEvent<HTMLElement>,
  ): PointerInput => ({
    type,
    world: worldOf(event),
    screen: screenOf(event),
    shift: event.shiftKey,
    alt: event.altKey,
    meta: event.ctrlKey || event.metaKey,
    button: 0,
    time: event.timeStamp,
  });

  // A selected item's connection dots start the connector tool. -----------------------------
  const beginConnect = (
    event: ReactPointerEvent<HTMLButtonElement>,
    item: BoardItem,
    side: ConcreteSide,
  ): void => {
    if (event.button !== 0) return;
    const rect = resolveWorldRect(store.items(), item.id);
    if (!rect) return;
    event.preventDefault();
    event.stopPropagation();
    capture(event.currentTarget, event.pointerId, true);
    const world = anchorOnRect(rect, side, 0.5);
    ui.setTool('connector');
    connecting.current = true;
    setConnectingNow(true);
    ui.pointer({
      type: 'down',
      world,
      screen: worldToScreen(store.viewport, world),
      shift: false,
      alt: false,
      meta: false,
      button: 0,
      time: event.timeStamp,
    });
  };
  const moveConnect = (event: ReactPointerEvent<HTMLButtonElement>): void => {
    if (!connecting.current) return;
    event.stopPropagation();
    ui.pointer(inputOf('move', event));
  };
  const endConnect = (event: ReactPointerEvent<HTMLButtonElement>): void => {
    if (!connecting.current) return;
    connecting.current = false;
    capture(event.currentTarget, event.pointerId, false);
    ui.pointer(inputOf('up', event));
    // A press that never became a drag leaves the connector tool, back to select.
    if (ui.state.get().tool === 'connector') ui.setTool('select');
    setConnectingNow(false);
  };

  // The bend handles of a selected connector. -----------------------------------------------
  const beginGesture = (
    event: ReactPointerEvent<HTMLButtonElement>,
    next: Omit<Gesture, 'startScreen' | 'points' | 'last'>,
  ): void => {
    if (event.button !== 0) return;
    event.preventDefault();
    event.stopPropagation();
    capture(event.currentTarget, event.pointerId, true);
    gesture.current = { ...next, startScreen: screenOf(event), points: null, last: null };
  };
  /** The dragged point, snapped to the other bends, the end anchors and (grid on) the grid. */
  const snapped = (current: Gesture, world: Point): Point => {
    const item = store.item(current.id);
    const resolved = item ? resolveConnectorItem(item, store.items()) : undefined;
    const result = snapWaypoint(world, {
      zoom: store.viewport.zoom,
      grid: getMeta(store.doc).get('grid') === true,
      others: current.base.filter((_, index) => current.kind === 'add' || index !== current.index),
      anchors: resolved ? [resolved.start.point, resolved.end.point] : [],
    });
    setGuides(result.guides);
    return result.point;
  };
  const moveGesture = (event: ReactPointerEvent<HTMLButtonElement>): void => {
    const current = gesture.current;
    if (!current) return;
    event.stopPropagation();
    if (current.kind === 'bend') {
      const world = snapped(current, worldOf(event));
      const points = [...current.base];
      points[current.index] = world;
      current.points = points;
      current.last = world;
      setDragging(points);
      return;
    }
    const screen = screenOf(event);
    const moved = Math.hypot(screen.x - current.startScreen.x, screen.y - current.startScreen.y);
    if (current.points === null && moved <= BEND_DRAG) return;
    const world = snapped(current, worldOf(event));
    const points = [...current.base];
    points.splice(current.index, 0, world);
    current.points = points;
    current.last = world;
    setDragging(points);
  };
  const endGesture = (event: ReactPointerEvent<HTMLButtonElement>): void => {
    const current = gesture.current;
    if (!current) return;
    gesture.current = null;
    capture(event.currentTarget, event.pointerId, false);
    setDragging(null);
    setGuides([]);
    if (current.last === null) return;
    // The engine commands: one transaction, one undo step, per gesture.
    store.gestureEnd();
    if (current.kind === 'bend') moveWaypoint(store, current.id, current.index, current.last);
    else addWaypoint(store, current.id, current.index, current.last);
    store.gestureEnd();
  };
  const cancelGesture = (event: ReactPointerEvent<HTMLButtonElement>): void => {
    if (!gesture.current) return;
    gesture.current = null;
    capture(event.currentTarget, event.pointerId, false);
    setDragging(null);
    setGuides([]);
  };
  const dropWaypoint = (id: string, index: number): void => {
    store.gestureEnd();
    removeWaypoint(store, id, index);
    store.gestureEnd();
  };

  // What to draw ---------------------------------------------------------------------------
  const selection = store.selection;
  const selectedId = selection.length === 1 ? selection[0] : undefined;
  const selected = selectedId === undefined ? undefined : store.item(selectedId);
  const moving = preview?.ghosts.some((ghost) => ghost.id !== null) ?? false;
  const idle = !readOnly && !moving;
  const editing = editingId === null ? undefined : store.item(editingId);

  const connectorPreview = preview?.connectorPreview ?? null;
  const targetId = connectorPreview === null ? null : connectorPreview.targetId;
  const targetRect = targetId === null ? undefined : resolveWorldRect(items, targetId);

  const dotItem =
    idle &&
    (tool === 'select' || connectingNow) &&
    selected !== undefined &&
    selected.t !== 'connector' &&
    selected.t !== 'frame' &&
    !selected.lock
      ? selected
      : undefined;
  const dotRect = dotItem === undefined ? undefined : resolveWorldRect(items, dotItem.id);

  const bendItem =
    idle && tool === 'select' && connectorPreview === null && selected?.t === 'connector'
      ? selected.lock
        ? undefined
        : selected
      : undefined;
  const bends =
    bendItem === undefined
      ? undefined
      : bendGeometry(bendItem, dragging ?? waypointsOf(bendItem), items);
  const waypoints = bends?.waypoints ?? [];
  const routePoints = bends?.route ?? [];
  const addAt = bends?.addAt;

  return (
    <div
      ref={rootRef}
      data-slot="connector-overlay"
      className="absolute inset-0"
      style={{ pointerEvents: 'none' }}
    >
      {(connectorPreview !== null || dragging !== null) && (
        <svg
          data-slot="connector-preview"
          aria-hidden="true"
          className="absolute inset-0 size-full overflow-visible"
        >
          <polyline
            fill="none"
            stroke="var(--accent)"
            strokeWidth={2}
            strokeDasharray="6 4"
            points={(dragging === null ? (connectorPreview?.points ?? []) : routePoints)
              .map((point) => {
                const at = worldToScreen(viewport, point);
                return `${String(at.x)},${String(at.y)}`;
              })
              .join(' ')}
          />
        </svg>
      )}
      {guides.map((guide, index) => (
        <div
          key={`wp-guide-${String(index)}`}
          data-slot="guide"
          className="absolute bg-accent"
          style={guideStyle(guide, viewport)}
        />
      ))}
      {targetRect !== undefined && (
        <div
          data-slot="connector-target"
          className="absolute rounded-[3px] border-2 border-accent"
          style={boxStyle(targetRect, viewport.zoom, worldToScreen(viewport, targetRect))}
        />
      )}
      {dotItem !== undefined &&
        dotRect !== undefined &&
        connectionDots(dotRect).map(({ side, point }) => {
          const at = worldToScreen(viewport, point);
          return (
            <button
              key={side}
              type="button"
              tabIndex={-1}
              data-bd-ui=""
              data-slot="connection-dot"
              data-side={side}
              aria-label={`Draw a connector from the ${SIDE_NAMES[side]} side`}
              onPointerDown={(event) => {
                beginConnect(event, dotItem, side);
              }}
              onPointerMove={moveConnect}
              onPointerUp={endConnect}
              onPointerCancel={endConnect}
              className="bd-cdot absolute cursor-crosshair rounded-full border-2 border-accent bg-surface p-0"
              style={{
                left: at.x - DOT / 2,
                top: at.y - DOT / 2,
                width: DOT,
                height: DOT,
                pointerEvents: 'auto',
              }}
            />
          );
        })}
      {bendItem !== undefined &&
        waypoints.map((point, index) => {
          const at = worldToScreen(viewport, point);
          return (
            <button
              key={`bend-${String(index)}`}
              type="button"
              tabIndex={-1}
              data-bd-ui=""
              data-slot="waypoint"
              aria-label="Move bend. Double-click or alt-click to remove it."
              onPointerDown={(event) => {
                // Alt-click removes the bend at once (a double click does too).
                if (event.altKey && event.button === 0) {
                  event.preventDefault();
                  event.stopPropagation();
                  dropWaypoint(bendItem.id, index);
                  return;
                }
                beginGesture(event, {
                  kind: 'bend',
                  id: bendItem.id,
                  index,
                  base: waypoints,
                });
              }}
              onPointerMove={moveGesture}
              onPointerUp={endGesture}
              onPointerCancel={cancelGesture}
              onDoubleClick={() => {
                dropWaypoint(bendItem.id, index);
              }}
              className="absolute cursor-move rounded-full border-2 border-accent bg-accent p-0"
              style={{
                left: at.x - BEND / 2,
                top: at.y - BEND / 2,
                width: BEND,
                height: BEND,
                pointerEvents: 'auto',
              }}
            />
          );
        })}
      {bendItem !== undefined && addAt !== undefined && (
        <AddBend
          at={worldToScreen(viewport, addAt)}
          hidden={dragging !== null}
          onDown={(event) => {
            const resolved = resolveConnectorItem(bendItem, items);
            if (!resolved) return;
            const index = insertionIndex(
              resolved.start.point,
              waypoints,
              resolved.end.point,
              addAt,
            );
            beginGesture(event, { kind: 'add', id: bendItem.id, index, base: waypoints });
          }}
          onMove={moveGesture}
          onUp={endGesture}
          onCancel={cancelGesture}
        />
      )}
      {editing?.t === 'connector' && <LabelEditor key={editing.id} ui={ui} item={editing} />}
    </div>
  );
}

function AddBend({
  at,
  hidden,
  onDown,
  onMove,
  onUp,
  onCancel,
}: {
  at: Point;
  /** Hidden while a bend is being dragged, but mounted: it holds the pointer capture. */
  hidden: boolean;
  onDown: (event: ReactPointerEvent<HTMLButtonElement>) => void;
  onMove: (event: ReactPointerEvent<HTMLButtonElement>) => void;
  onUp: (event: ReactPointerEvent<HTMLButtonElement>) => void;
  onCancel: (event: ReactPointerEvent<HTMLButtonElement>) => void;
}) {
  return (
    <button
      type="button"
      tabIndex={-1}
      data-bd-ui=""
      data-slot="add-bend"
      aria-label="Drag to add a bend"
      onPointerDown={onDown}
      onPointerMove={onMove}
      onPointerUp={onUp}
      onPointerCancel={onCancel}
      className="absolute cursor-move rounded-full border-2 border-accent bg-surface p-0"
      style={{
        left: at.x - BEND / 2,
        top: at.y - BEND / 2,
        width: BEND,
        height: BEND,
        pointerEvents: 'auto',
        ...(hidden ? { opacity: 0 } : {}),
      }}
    />
  );
}
