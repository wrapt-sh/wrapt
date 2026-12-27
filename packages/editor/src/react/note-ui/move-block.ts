import { Extension } from '@tiptap/core';
import type { Node as PMNode } from '@tiptap/pm/model';
import { NodeSelection, TextSelection, type EditorState } from '@tiptap/pm/state';
import type { EditorView } from '@tiptap/pm/view';
import { ySyncPluginKey } from '@tiptap/y-tiptap';
import * as Y from 'yjs';

/**
 * Mod-Shift-ArrowUp / Mod-Shift-ArrowDown (PRD-02 §6, UI5 D5): move the block holding the
 * selection one block up or down; a list item moves within its list. A selection that spans
 * several sibling blocks moves all of them together. The selection travels with the blocks. At the
 * edge nothing happens, and a read-only editor refuses.
 *
 * Yjs has no move operation, so a reorder is a delete plus an insert of one Y element. Rewriting
 * the moved blocks would lose a peer's concurrent edit inside them, so the move is expressed the
 * other way round: the ONE neighbour that the range passes is cloned to the other side of it, and
 * the Y elements of the moved blocks stay intact (a concurrent edit merges into them). A
 * concurrent edit to that neighbour in the same sync window can still be lost; that is the limit
 * of Yjs without a move type.
 */

const ITEMS = new Set(['listItem', 'taskItem']);

type Plan = {
  /** Depth of the node holding the siblings (0 is the document). */
  parentDepth: number;
  /** Indexes of the first and last moved sibling in that parent. */
  first: number;
  last: number;
  /** Position at which the parent's content starts. */
  contentStart: number;
};

/** The sibling range to move: every block the selection touches, at the deepest shared level. */
function planMove(state: EditorState): Plan | null {
  const { selection } = state;
  const { $from, $to } = selection;
  if ($from.depth === 0) {
    // A node selection of a top-level block (a card, a rule).
    if (!(selection instanceof NodeSelection)) return null;
    return { parentDepth: 0, first: $from.index(), last: $from.index(), contentStart: 0 };
  }
  const shared = $from.sharedDepth($to.pos);
  // Innermost list item first, then outwards; the top-level block is the last resort.
  for (let d = $from.depth; d >= 1; d -= 1) {
    if (!ITEMS.has($from.node(d).type.name)) continue;
    if (d - 1 > shared) continue;
    return rangeAt(state, d - 1);
  }
  return rangeAt(state, 0);
}

function rangeAt(state: EditorState, parentDepth: number): Plan {
  const { $from, $to } = state.selection;
  return {
    parentDepth,
    first: $from.index(parentDepth),
    last: $to.index(parentDepth),
    contentStart: parentDepth === 0 ? 0 : $from.start(parentDepth),
  };
}

const offsetOf = (parent: PMNode, index: number): number => {
  let at = 0;
  for (let i = 0; i < index; i += 1) at += parent.child(i).nodeSize;
  return at;
};

/** The Y element holding the moved siblings, found by the same child indexes as in ProseMirror. */
function yParentOf(state: EditorState, fragment: Y.XmlFragment, parentDepth: number) {
  let current: Y.XmlFragment | Y.XmlElement = fragment;
  let node: PMNode = state.doc;
  const { $from } = state.selection;
  for (let d = 0; d < parentDepth; d += 1) {
    const index = $from.index(d);
    const child: unknown = current.get(index);
    if (!(child instanceof Y.XmlElement) || current.length !== node.childCount) return null;
    current = child;
    node = node.child(index);
  }
  return current.length === node.childCount ? current : null;
}

/** The selection after the range moved by `delta` (every endpoint lies inside the range). */
function shifted(state: EditorState, doc: PMNode, delta: number) {
  const { selection } = state;
  if (selection instanceof NodeSelection) return NodeSelection.create(doc, selection.from + delta);
  return TextSelection.create(doc, selection.anchor + delta, selection.head + delta);
}

function moveInYjs(
  view: EditorView,
  plan: Plan,
  direction: -1 | 1,
  neighbourSize: number,
  parent: PMNode,
): boolean {
  const sync: ReturnType<typeof ySyncPluginKey.getState> | undefined = ySyncPluginKey.getState(
    view.state,
  );
  if (sync == null) return false;
  if (sync.binding.projectionError !== null || sync.snapshot != null) return true;
  const yParent = yParentOf(view.state, sync.type, plan.parentDepth);
  if (yParent === null) return true;
  const neighbourIndex = direction === 1 ? plan.last + 1 : plan.first - 1;
  const neighbour: unknown = yParent.get(neighbourIndex);
  if (!(neighbour instanceof Y.XmlElement)) return true;
  const state = view.state;
  const delta = direction === 1 ? neighbourSize : -neighbourSize;
  // The origin is the sync plugin key: the undo manager tracks it, so Mod-Z undoes the move.
  sync.doc.transact(() => {
    const clone = neighbour.clone();
    yParent.delete(neighbourIndex, 1);
    yParent.insert(direction === 1 ? plan.first : plan.last, [clone]);
  }, ySyncPluginKey);
  // y-tiptap has rendered the new order into the editor state; pin the selection to the same text.
  const moved = view.state;
  if (moved.doc.childCount !== state.doc.childCount || parent.childCount === 0) return true;
  try {
    view.dispatch(moved.tr.setSelection(shifted(state, moved.doc, delta)).scrollIntoView());
  } catch {
    // The restored selection is already on the moved text; leave it.
  }
  return true;
}

export const moveBlock = Extension.create({
  name: 'wraptMoveBlock',
  priority: 60000,
  addKeyboardShortcuts() {
    const move = (direction: -1 | 1) => (): boolean => {
      const { editor } = this;
      if (!editor.isEditable) return false;
      const { state, view } = editor;
      const plan = planMove(state);
      if (plan === null) return true;
      const parent =
        plan.parentDepth === 0 ? state.doc : state.selection.$from.node(plan.parentDepth);
      const neighbourIndex = direction === 1 ? plan.last + 1 : plan.first - 1;
      if (neighbourIndex < 0 || neighbourIndex >= parent.childCount) return true;
      const neighbour = parent.child(neighbourIndex);
      const delta = direction === 1 ? neighbour.nodeSize : -neighbour.nodeSize;

      if (ySyncPluginKey.getState(state) != null) {
        return moveInYjs(view, plan, direction, neighbour.nodeSize, parent);
      }

      // No collaboration: the same shape in ProseMirror, the neighbour crosses the range.
      const rangeStart = plan.contentStart + offsetOf(parent, plan.first);
      const rangeEnd = plan.contentStart + offsetOf(parent, plan.last + 1);
      const tr = state.tr;
      if (direction === 1) {
        tr.delete(rangeEnd, rangeEnd + neighbour.nodeSize).insert(rangeStart, neighbour);
      } else {
        tr.delete(rangeStart - neighbour.nodeSize, rangeStart).insert(
          rangeEnd - neighbour.nodeSize,
          neighbour,
        );
      }
      tr.setSelection(shifted(state, tr.doc, delta));
      view.dispatch(tr.scrollIntoView());
      return true;
    };
    return {
      'Mod-Shift-ArrowUp': move(-1),
      'Mod-Shift-ArrowDown': move(1),
    };
  },
});
