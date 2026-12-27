import type * as Y from 'yjs';
import type { Point } from '../geometry/rect.ts';
import { worldToScreen } from '../geometry/viewport.ts';
import { addItem } from '../model/items.ts';
import type { Geometry } from '../model/types.ts';
import { id, makeStore, must, USER } from '../store/fixtures.ts';
import type { TestStore } from '../store/fixtures.ts';
import { makeItem } from '../testing/index.ts';
import { ToolController } from './controller.ts';
import type { KeyInput, ToolOutput } from './types.ts';

export { id, must };

export interface Rig extends TestStore {
  c: ToolController;
}

/** A store, a tool controller over it and a manual clock. */
export function rig(seed = 1): Rig {
  const made = makeStore(seed);
  return { ...made, c: new ToolController(made.store) };
}

export interface Mods {
  shift?: boolean;
  alt?: boolean;
  meta?: boolean;
  button?: number;
}

let tick = 0;

/** Sends a pointer event at a world point (the screen point follows the viewport). */
export function pointer(
  rig: Rig,
  type: 'down' | 'move' | 'up' | 'dblclick',
  at: Point,
  mods: Mods = {},
): ToolOutput {
  tick += 16;
  return rig.c.pointer({
    type,
    world: at,
    screen: worldToScreen(rig.store.viewport, at),
    shift: mods.shift ?? false,
    alt: mods.alt ?? false,
    meta: mods.meta ?? false,
    button: mods.button ?? 0,
    time: tick,
  });
}

/** Press at `from`, move through `via` to `to`, release. Returns every output in order. */
export function drag(
  rig: Rig,
  from: Point,
  to: Point,
  mods: Mods = {},
  via: Point[] = [],
): ToolOutput[] {
  const outputs = [pointer(rig, 'down', from, mods)];
  for (const point of [...via, to]) outputs.push(pointer(rig, 'move', point, mods));
  outputs.push(pointer(rig, 'up', to, mods));
  return outputs;
}

export function key(
  rig: Rig,
  k: string,
  mods: Mods = {},
  type: 'down' | 'up' = 'down',
): ToolOutput {
  const input: KeyInput = {
    type,
    key: k,
    shift: mods.shift ?? false,
    alt: mods.alt ?? false,
    meta: mods.meta ?? false,
  };
  return rig.c.key(input);
}

export function geometry(rig: Rig, itemId: string): Geometry {
  return must(rig.store.item(itemId)).g;
}

const SETUP = 'setup';

/**
 * The tools board: frame F (0,300 400x300), sticky A (0,0 100x100), sticky B (300,0 100x100),
 * sticky D (600,0 100x100) and sticky C inside the frame (frame-relative 50,50: world 50,350).
 * Written with a non-local origin, so none of it is on the undo stack.
 */
export function toolsBoard(doc: Y.Doc): void {
  const spec = (o: Parameters<typeof makeItem>[0]): ReturnType<typeof makeItem> =>
    makeItem({ by: USER, ...o });
  addItem(doc, spec({ id: id('F'), t: 'frame', g: [0, 300, 400, 300, 0, null], z: 'a0' }), SETUP);
  addItem(doc, spec({ id: id('A'), g: [0, 0, 100, 100, 0, null], z: 'a1', text: 'alpha' }), SETUP);
  addItem(doc, spec({ id: id('B'), g: [300, 0, 100, 100, 0, null], z: 'a2', text: 'beta' }), SETUP);
  addItem(
    doc,
    spec({ id: id('D'), g: [600, 0, 100, 100, 0, null], z: 'a3', text: 'delta' }),
    SETUP,
  );
  addItem(
    doc,
    spec({ id: id('C'), g: [50, 50, 100, 100, 0, id('F')], z: 'a4', text: 'gamma' }),
    SETUP,
  );
}
