import type { Point, Rect } from '../geometry/rect.ts';
import { expandRect, rectCentre, rotatePoint, rotatedBBox, unionRects } from '../geometry/rect.ts';
import { frameForRect } from '../geometry/frames.ts';
import {
  indexById,
  readAllItems,
  reparent,
  resolveWorldRect,
  setUpdatedAt,
} from '../model/items.ts';
import type { WorldRect } from '../model/items.ts';
import { isAttachedEndpoint, parseEndpoint, typeCanRotate, typeHasText } from '../model/types.ts';
import { resolveConnector } from '../router/connector.ts';
import { snapMove, snapResize } from '../snapping/snap.ts';
import type { Guide, ResizeHandle } from '../snapping/snap.ts';
import {
  duplicateItems,
  moveItems,
  resizeItem,
  rotateItem,
  setConnectorEnds,
} from '../store/commands.ts';
import type { ConnectorEnd } from '../store/commands.ts';
import type { BoardStore } from '../store/store.ts';
import { endTarget, previewRoute } from './connector.ts';
import type { EndTarget } from './connector.ts';
import { hitItem } from './hit.ts';
import {
  DRAG_THRESHOLD,
  emptyPreview,
  makeOutput,
  rectFromPoints,
  screenDistance,
} from './types.ts';
import type {
  Effect,
  Ghost,
  Handle,
  HandleKind,
  PointerInput,
  Tool,
  ToolHost,
  ToolOutput,
} from './types.ts';

/** Screen radius in px of a handle's pick area. */
const HANDLE_RADIUS = 8;
/** Distance in screen px of the rotation handle above the top edge. */
const ROTATE_OFFSET = 24;
/** Rotation snaps to this step (degrees) while Shift is held. */
export const ROTATE_STEP = 15;
/** Items within this many screen px of the dragged bounds are snap candidates. */
const SNAP_REACH = 400;

const CURSORS: Record<HandleKind, string> = {
  n: 'ns-resize',
  s: 'ns-resize',
  e: 'ew-resize',
  w: 'ew-resize',
  ne: 'nesw-resize',
  sw: 'nesw-resize',
  nw: 'nwse-resize',
  se: 'nwse-resize',
  rotate: 'grab',
  'end-a': 'crosshair',
  'end-b': 'crosshair',
};

const RESIZE_POINTS: readonly { kind: ResizeHandle; fx: number; fy: number }[] = [
  { kind: 'n', fx: 0.5, fy: 0 },
  { kind: 'ne', fx: 1, fy: 0 },
  { kind: 'e', fx: 1, fy: 0.5 },
  { kind: 'se', fx: 1, fy: 1 },
  { kind: 's', fx: 0.5, fy: 1 },
  { kind: 'sw', fx: 0, fy: 1 },
  { kind: 'w', fx: 0, fy: 0.5 },
  { kind: 'nw', fx: 0, fy: 0 },
];

type Drag =
  | { kind: 'ignore' }
  | {
      kind: 'pending';
      hit: string;
      startWorld: Point;
      startScreen: Point;
      wasSelected: boolean;
      shift: boolean;
    }
  | { kind: 'move'; ids: string[]; startWorld: Point; dup: boolean; delta: Point }
  | { kind: 'marquee'; start: Point; startScreen: Point; base: string[]; rect: Rect | null }
  | {
      kind: 'resize';
      id: string;
      handle: ResizeHandle;
      start: WorldRect;
      startWorld: Point;
      world: Rect;
    }
  | { kind: 'rotate'; id: string; rect: WorldRect; degrees: number }
  | { kind: 'end'; id: string; which: 'a' | 'b'; target: EndTarget };

interface MovePlan {
  dx: number;
  dy: number;
  guides: Guide[];
  ghosts: Ghost[];
  targets: string[];
}

function unique(ids: readonly string[]): string[] {
  return Array.from(new Set(ids));
}

/**
 * After a drop, sets the frame of each item by its centre (a frame never nests, connectors and
 * locked items are left), reading the document directly so it is correct inside the transaction
 * that moved the items. Items whose frame moved with them keep it.
 */
function dropFrames(store: BoardStore, ids: readonly string[]): void {
  const all = readAllItems(store.doc);
  const byId = indexById(all);
  const set = new Set(ids);
  for (const id of ids) {
    const item = byId.get(id);
    if (!item || item.t === 'frame' || item.t === 'connector' || item.lock) continue;
    const parent = item.g[5];
    if (parent !== null && set.has(parent)) continue;
    const world = resolveWorldRect(byId, id);
    if (!world) continue;
    const frame = frameForRect(all, world, id) ?? null;
    if (frame !== parent && reparent(store.doc, id, frame)) {
      setUpdatedAt(store.doc, id, store.now());
    }
  }
}

/**
 * The selection tool: click, shift-click, marquee, drag to move (with snapping, frame drop and
 * Alt to duplicate), eight resize handles, a rotation handle and connector end handles. While the
 * pointer is down it only emits a preview; on release it applies ONE command and ends the gesture.
 */
export class SelectTool implements Tool {
  private drag: Drag | undefined;

  constructor(private readonly host: ToolHost) {}

  get active(): boolean {
    return this.drag !== undefined;
  }

  // Handles -----------------------------------------------------------------------------------

  /** The handles of the current selection: eight resize and one rotate, or connector ends. */
  handles(): Handle[] {
    const store = this.host.store;
    if (store.selection.length !== 1) return [];
    const id = store.selection[0];
    const item = id === undefined ? undefined : store.item(id);
    if (id === undefined || !item || item.lock) return [];
    if (item.t === 'connector') {
      const resolved = resolveConnector(store.items(), id);
      if (!resolved) return [];
      return [
        { kind: 'end-a', point: resolved.start.point },
        { kind: 'end-b', point: resolved.end.point },
      ];
    }
    const rect = resolveWorldRect(store.items(), id);
    if (!rect) return [];
    const centre = rectCentre(rect);
    const handles: Handle[] = RESIZE_POINTS.map((spec) => ({
      kind: spec.kind,
      point: rotatePoint(
        { x: rect.x + rect.w * spec.fx, y: rect.y + rect.h * spec.fy },
        centre,
        rect.r,
      ),
    }));
    if (typeCanRotate(item.t)) {
      handles.push({
        kind: 'rotate',
        point: rotatePoint(
          { x: centre.x, y: rect.y - ROTATE_OFFSET / store.viewport.zoom },
          centre,
          rect.r,
        ),
      });
    }
    return handles;
  }

  private handleAt(world: Point): Handle | undefined {
    const radius = HANDLE_RADIUS / this.host.store.viewport.zoom;
    let best: Handle | undefined;
    let bestDistance = Infinity;
    for (const handle of this.handles()) {
      const distance = Math.hypot(handle.point.x - world.x, handle.point.y - world.y);
      if (distance <= radius && distance < bestDistance) {
        best = handle;
        bestDistance = distance;
      }
    }
    return best;
  }

  idle(): ToolOutput {
    const preview = emptyPreview();
    preview.handles = this.handles();
    return makeOutput(preview, 'default');
  }

  cancel(): ToolOutput {
    const marquee = this.drag?.kind === 'marquee';
    this.drag = undefined;
    if (marquee) this.host.store.gestureEnd();
    return this.idle();
  }

  // Events ------------------------------------------------------------------------------------

  pointer(input: PointerInput): ToolOutput {
    switch (input.type) {
      case 'down':
        return this.down(input);
      case 'move':
        return this.move(input);
      case 'up':
        return this.up(input);
      case 'dblclick':
        return this.doubleClick(input);
    }
  }

  private hover(input: PointerInput): ToolOutput {
    const handle = this.handleAt(input.world);
    const out = this.idle();
    return { ...out, cursor: handle ? CURSORS[handle.kind] : 'default' };
  }

  private down(input: PointerInput): ToolOutput {
    const store = this.host.store;
    if (input.button !== 0) return this.idle();
    this.drag = undefined;
    const handle = this.handleAt(input.world);
    const id = store.selection[0];
    if (handle && id !== undefined) {
      const rect = resolveWorldRect(store.items(), id);
      if (handle.kind === 'rotate' && rect) {
        this.drag = { kind: 'rotate', id, rect, degrees: rect.r };
      } else if (handle.kind === 'end-a' || handle.kind === 'end-b') {
        this.drag = {
          kind: 'end',
          id,
          which: handle.kind === 'end-a' ? 'a' : 'b',
          target: { end: { x: handle.point.x, y: handle.point.y }, itemId: null },
        };
      } else if (rect && handle.kind !== 'rotate') {
        this.drag = {
          kind: 'resize',
          id,
          handle: handle.kind,
          start: rect,
          startWorld: input.world,
          world: { x: rect.x, y: rect.y, w: rect.w, h: rect.h },
        };
      }
      return this.idle();
    }
    const hit = hitItem(store, input.world);
    if (hit !== undefined) {
      const wasSelected = store.selection.includes(hit);
      if (input.shift) {
        if (wasSelected) {
          store.removeFromSelection([hit]);
          this.drag = { kind: 'ignore' };
          return this.idle();
        }
        store.addToSelection([hit]);
      } else if (!wasSelected) {
        store.select([hit]);
      }
      this.drag = {
        kind: 'pending',
        hit,
        startWorld: input.world,
        startScreen: input.screen,
        wasSelected,
        shift: input.shift,
      };
      return this.idle();
    }
    const base = input.shift ? [...store.selection] : [];
    if (!input.shift) store.clearSelection();
    this.drag = {
      kind: 'marquee',
      start: input.world,
      startScreen: input.screen,
      base,
      rect: null,
    };
    return this.idle();
  }

  private move(input: PointerInput): ToolOutput {
    const drag = this.drag;
    const store = this.host.store;
    if (!drag) return this.hover(input);
    switch (drag.kind) {
      case 'ignore':
        return this.idle();
      case 'pending': {
        if (screenDistance(drag.startScreen, input.screen) <= DRAG_THRESHOLD) return this.idle();
        const next: Drag = {
          kind: 'move',
          ids: unique(store.selection),
          startWorld: drag.startWorld,
          dup: input.alt,
          delta: { x: 0, y: 0 },
        };
        this.drag = next;
        return this.moving(next, input);
      }
      case 'move':
        drag.dup = input.alt;
        return this.moving(drag, input);
      case 'marquee':
        return this.marquee(drag, input);
      case 'resize':
        return this.resizing(drag, input);
      case 'rotate':
        return this.rotating(drag, input);
      case 'end':
        return this.endDrag(drag, input);
    }
  }

  private up(input: PointerInput): ToolOutput {
    const drag = this.drag;
    const store = this.host.store;
    this.drag = undefined;
    if (!drag) return this.hover(input);
    let committed = false;
    switch (drag.kind) {
      case 'ignore':
        break;
      case 'pending':
        // A click on a member of a multi-selection selects just that item.
        if (!drag.shift && drag.wasSelected && store.selection.length > 1) store.select([drag.hit]);
        break;
      case 'move':
        drag.dup = input.alt;
        committed = this.commitMove(drag, input);
        break;
      case 'marquee':
        break;
      case 'resize':
        committed = this.commitResize(drag, input);
        break;
      case 'rotate':
        committed = this.commitRotate(drag, input);
        break;
      case 'end':
        committed = this.commitEnd(drag, input);
        break;
    }
    store.gestureEnd();
    const out = this.hover(input);
    return { ...out, committed };
  }

  private doubleClick(input: PointerInput): ToolOutput {
    const store = this.host.store;
    this.drag = undefined;
    const hit = hitItem(store, input.world);
    const item = hit === undefined ? undefined : store.item(hit);
    const effects: Effect[] = [];
    if (hit !== undefined && item && (typeHasText(item.t) || item.t === 'connector')) {
      store.select([hit]);
      effects.push({ type: 'edit-text', id: hit });
    }
    const out = this.idle();
    return { ...out, effects };
  }

  // Move --------------------------------------------------------------------------------------

  private planMove(drag: Extract<Drag, { kind: 'move' }>, input: PointerInput): MovePlan {
    const store = this.host.store;
    const items = store.items();
    const index = store.index;
    let dx = input.world.x - drag.startWorld.x;
    let dy = input.world.y - drag.startWorld.y;
    if (input.shift) {
      if (Math.abs(dx) >= Math.abs(dy)) dy = 0;
      else dx = 0;
    }
    // A duplicate drag copies locked items too; a plain move leaves them where they are.
    const picked = drag.ids.filter((id) => {
      const item = items.get(id);
      return item !== undefined && (drag.dup || !item.lock);
    });
    const pickedSet = new Set(picked);
    const targets = picked.filter((id) => {
      const parent = items.get(id)?.g[5] ?? null;
      return parent === null || !pickedSet.has(parent);
    });
    // The things that travel: the targets and the children of moved frames.
    const travelling = new Set<string>(targets);
    for (const id of targets) for (const child of index.childrenOf(id)) travelling.add(child);
    const rects = new Map<string, WorldRect>();
    for (const id of travelling) {
      const item = items.get(id);
      const rect = resolveWorldRect(items, id);
      if (item && item.t !== 'connector' && rect) rects.set(id, rect);
    }
    const bounds = unionRects(Array.from(rects.values(), (rect) => rotatedBBox(rect)));
    let guides: Guide[] = [];
    if (bounds && !input.meta) {
      const reach = expandRect(
        { x: bounds.x + dx, y: bounds.y + dy, w: bounds.w, h: bounds.h },
        SNAP_REACH / store.viewport.zoom,
      );
      const others: Rect[] = [];
      for (const entry of index.search(reach)) {
        if (entry.kind !== 'item' || travelling.has(entry.id)) continue;
        const rect = resolveWorldRect(items, entry.id);
        if (rect) others.push(rotatedBBox(rect));
      }
      const snapped = snapMove(
        { x: bounds.x + dx, y: bounds.y + dy, w: bounds.w, h: bounds.h },
        others,
        { zoom: store.viewport.zoom, grid: this.host.gridSnap() },
      );
      dx += snapped.dx;
      dy += snapped.dy;
      guides = snapped.guides;
    }
    const ghosts: Ghost[] = [];
    for (const [id, rect] of rects) {
      ghosts.push({
        id: drag.dup ? null : id,
        rect: { x: rect.x + dx, y: rect.y + dy, w: rect.w, h: rect.h },
        rotation: rect.r,
      });
    }
    return { dx, dy, guides, ghosts, targets };
  }

  private moving(drag: Extract<Drag, { kind: 'move' }>, input: PointerInput): ToolOutput {
    const plan = this.planMove(drag, input);
    drag.delta = { x: plan.dx, y: plan.dy };
    const preview = emptyPreview();
    preview.ghosts = plan.ghosts;
    preview.guides = plan.guides;
    return makeOutput(preview, drag.dup ? 'copy' : 'move');
  }

  private commitMove(drag: Extract<Drag, { kind: 'move' }>, input: PointerInput): boolean {
    const store = this.host.store;
    const plan = this.planMove(drag, input);
    if (plan.dx === 0 && plan.dy === 0 && !drag.dup) return false;
    store.gestureEnd();
    let changed = false;
    let created: string[] = [];
    store.transact(() => {
      if (drag.dup) {
        created = duplicateItems(store, plan.targets, { x: plan.dx, y: plan.dy });
        dropFrames(store, created);
        changed = created.length > 0;
      } else {
        const moved = moveItems(store, plan.targets, plan.dx, plan.dy);
        dropFrames(store, moved);
        changed = moved.length > 0;
      }
    });
    // The selection check needs the committed snapshot, so select the copies after the commit.
    if (created.length > 0) store.select(created);
    return changed;
  }

  // Marquee -----------------------------------------------------------------------------------

  private marquee(drag: Extract<Drag, { kind: 'marquee' }>, input: PointerInput): ToolOutput {
    const store = this.host.store;
    if (drag.rect === null && screenDistance(drag.startScreen, input.screen) <= DRAG_THRESHOLD) {
      return this.idle();
    }
    const rect = rectFromPoints(drag.start, input.world);
    drag.rect = rect;
    // Frames join only when fully inside; everything else when touched.
    const inside = new Set(store.index.idsInRect(rect, { mode: 'contain' }));
    const hits = store.index.idsInRect(rect).filter((id) => {
      const item = store.item(id);
      return item !== undefined && (item.t !== 'frame' || inside.has(id));
    });
    store.select([...drag.base, ...hits]);
    const preview = emptyPreview();
    preview.marquee = rect;
    return makeOutput(preview, 'default');
  }

  // Resize ------------------------------------------------------------------------------------

  // The world rect after dragging `handle` to the pointer, in the item's own rotated axes.
  private resizedRect(
    drag: Extract<Drag, { kind: 'resize' }>,
    input: PointerInput,
  ): {
    rect: Rect;
    guides: Guide[];
  } {
    const store = this.host.store;
    const start = drag.start;
    const centre = rectCentre(start);
    const zero: Point = { x: 0, y: 0 };
    // The pointer movement in the item's unrotated axes.
    const delta = rotatePoint(
      { x: input.world.x - drag.startWorld.x, y: input.world.y - drag.startWorld.y },
      zero,
      -start.r,
    );
    let left = start.x;
    let right = start.x + start.w;
    let top = start.y;
    let bottom = start.y + start.h;
    if (drag.handle.includes('w')) left = Math.min(left + delta.x, right - 1);
    if (drag.handle.includes('e')) right = Math.max(right + delta.x, left + 1);
    if (drag.handle.includes('n')) top = Math.min(top + delta.y, bottom - 1);
    if (drag.handle.includes('s')) bottom = Math.max(bottom + delta.y, top + 1);
    let local: Rect = { x: left, y: top, w: right - left, h: bottom - top };
    let guides: Guide[] = [];
    if (start.r === 0 && !input.meta) {
      const items = store.items();
      const others: Rect[] = [];
      const reach = expandRect(local, SNAP_REACH / store.viewport.zoom);
      for (const entry of store.index.search(reach)) {
        if (entry.kind !== 'item' || entry.id === drag.id) continue;
        const rect = resolveWorldRect(items, entry.id);
        if (rect) others.push(rotatedBBox(rect));
      }
      const snapped = snapResize(local, drag.handle, others, {
        zoom: store.viewport.zoom,
        grid: this.host.gridSnap(),
      });
      local = snapped.rect;
      guides = snapped.guides;
    }
    // The centre moved inside the rotated axes; carry it back to the world.
    const worldCentre = rotatePoint(rectCentre(local), centre, start.r);
    return {
      rect: {
        x: worldCentre.x - local.w / 2,
        y: worldCentre.y - local.h / 2,
        w: local.w,
        h: local.h,
      },
      guides,
    };
  }

  private resizing(drag: Extract<Drag, { kind: 'resize' }>, input: PointerInput): ToolOutput {
    const { rect, guides } = this.resizedRect(drag, input);
    drag.world = rect;
    const preview = emptyPreview();
    preview.ghosts.push({ id: drag.id, rect, rotation: drag.start.r });
    preview.guides = guides;
    return makeOutput(preview, CURSORS[drag.handle]);
  }

  private commitResize(drag: Extract<Drag, { kind: 'resize' }>, input: PointerInput): boolean {
    const store = this.host.store;
    const { rect } = this.resizedRect(drag, input);
    const item = store.item(drag.id);
    if (!item) return false;
    const unchanged =
      rect.x === drag.start.x &&
      rect.y === drag.start.y &&
      rect.w === drag.start.w &&
      rect.h === drag.start.h;
    if (unchanged) return false;
    // Children store frame-relative geometry.
    const parent = item.g[5] === null ? undefined : store.item(item.g[5]);
    const ox = parent ? parent.g[0] : 0;
    const oy = parent ? parent.g[1] : 0;
    store.gestureEnd();
    return resizeItem(store, drag.id, { x: rect.x - ox, y: rect.y - oy, w: rect.w, h: rect.h });
  }

  // Rotate ------------------------------------------------------------------------------------

  private angleFor(drag: Extract<Drag, { kind: 'rotate' }>, input: PointerInput): number {
    const centre = rectCentre(drag.rect);
    const radians = Math.atan2(input.world.y - centre.y, input.world.x - centre.x);
    let degrees = (radians * 180) / Math.PI + 90;
    if (input.shift) degrees = Math.round(degrees / ROTATE_STEP) * ROTATE_STEP;
    return ((degrees % 360) + 360) % 360;
  }

  private rotating(drag: Extract<Drag, { kind: 'rotate' }>, input: PointerInput): ToolOutput {
    drag.degrees = this.angleFor(drag, input);
    const preview = emptyPreview();
    preview.ghosts.push({
      id: drag.id,
      rect: { x: drag.rect.x, y: drag.rect.y, w: drag.rect.w, h: drag.rect.h },
      rotation: drag.degrees,
    });
    return makeOutput(preview, 'grabbing');
  }

  private commitRotate(drag: Extract<Drag, { kind: 'rotate' }>, input: PointerInput): boolean {
    const degrees = this.angleFor(drag, input);
    if (degrees === drag.rect.r) return false;
    this.host.store.gestureEnd();
    return rotateItem(this.host.store, drag.id, degrees);
  }

  // Connector ends ----------------------------------------------------------------------------

  private otherEnd(id: string, which: 'a' | 'b'): ConnectorEnd | undefined {
    const item = this.host.store.item(id);
    const other = parseEndpoint(item?.c?.[which === 'a' ? 'b' : 'a']);
    if (!other) return undefined;
    return isAttachedEndpoint(other)
      ? { i: other.i, s: other.s, o: other.o }
      : { x: other.x, y: other.y };
  }

  private endDrag(drag: Extract<Drag, { kind: 'end' }>, input: PointerInput): ToolOutput {
    const store = this.host.store;
    drag.target = endTarget(store, input.world);
    const other = this.otherEnd(drag.id, drag.which);
    const preview = emptyPreview();
    if (other) {
      preview.connectorPreview = {
        points:
          drag.which === 'a'
            ? previewRoute(store, drag.target.end, other)
            : previewRoute(store, other, drag.target.end),
        targetId: drag.target.itemId,
      };
    }
    return makeOutput(preview, 'crosshair');
  }

  private commitEnd(drag: Extract<Drag, { kind: 'end' }>, input: PointerInput): boolean {
    const store = this.host.store;
    const target = endTarget(store, input.world);
    store.gestureEnd();
    return setConnectorEnds(
      store,
      drag.id,
      drag.which === 'a' ? { a: target.end } : { b: target.end },
    );
  }
}
