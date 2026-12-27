import type { Editor } from '@tiptap/core';
import { DragHandle } from '@tiptap/extension-drag-handle-react';
import { GripVertical, Plus } from 'lucide-react';
import { useRef, useState, useSyncExternalStore } from 'react';
import type { SlashStore } from './slash-menu.ts';

/**
 * The block gutter (mockup `.blk-gutter`): "+" adds an empty paragraph below the hovered block
 * and opens the slash menu; the grip drags the block (TipTap's `DragHandle`). Hidden on phones,
 * as in the mockup, and while the page is read-only (the component is not rendered then).
 */

const NARROW = '(max-width: 639px)';
/** A constant: `DragHandle` registers its plugin again whenever this object changes. */
const POSITION = { placement: 'left-start', strategy: 'absolute' } as const;

function subscribeNarrow(notify: () => void): () => void {
  if (typeof window.matchMedia !== 'function') return () => undefined;
  const query = window.matchMedia(NARROW);
  query.addEventListener('change', notify);
  return () => {
    query.removeEventListener('change', notify);
  };
}
const isNarrow = (): boolean =>
  typeof window.matchMedia === 'function' && window.matchMedia(NARROW).matches;

export function BlockGutter({ editor, slash }: { editor: Editor; slash: SlashStore }) {
  const narrow = useSyncExternalStore(subscribeNarrow, isNarrow);
  const hovered = useRef<number | null>(null);
  const [shift, setShift] = useState(0);
  if (narrow) return null;
  return (
    <DragHandle
      editor={editor}
      className="blk-gutter"
      computePositionConfig={POSITION}
      onNodeChange={({ node, pos }) => {
        hovered.current = node === null ? null : pos;
        if (node === null) return;
        // Centre the 24 px buttons on the block's first line (the mockup's `top` rule).
        const dom = editor.view.nodeDOM(pos);
        if (!(dom instanceof HTMLElement)) return;
        const lineHeight = parseFloat(getComputedStyle(dom).lineHeight);
        const height = dom.getBoundingClientRect().height;
        const line = Number.isFinite(lineHeight) ? lineHeight : 24;
        setShift(Math.max(0, (Math.min(line, height) - 24) / 2));
      }}
    >
      <div className="blk-gutter-in" style={{ marginTop: shift }}>
        <button
          type="button"
          aria-label="Add a block below"
          title="Click to add a block below"
          onMouseDown={(event) => {
            event.preventDefault();
          }}
          onClick={() => {
            if (hovered.current !== null) slash.openBelow(hovered.current);
          }}
        >
          <Plus size={14} aria-hidden="true" />
        </button>
        <span className="grip" role="img" aria-label="Drag to move" title="Drag to move">
          <GripVertical size={14} aria-hidden="true" />
        </span>
      </div>
    </DragHandle>
  );
}
