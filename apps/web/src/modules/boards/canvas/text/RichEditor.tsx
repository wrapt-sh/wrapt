import { blocksEqual, isTextWithinLimit } from '@wrapt/board-engine';
import * as Y from 'yjs';
import { useEffect, useLayoutEffect, useRef, type CSSProperties, type KeyboardEvent } from 'react';
import type { BoardUi } from '../board-ui';
import { useStoreChange } from '../store-hooks';
import { blocksToDom, caretOffset, domToBlocks, placeCaret } from './dom-blocks';
import { execFormat } from './format';
import { blocksLength, modelBlocks, writeItemText, writeItemTextSince } from './write';

/** Classes that make lists, links and chips look right in the editor and in the static text. */
export const RICH_TEXT_CLASS =
  'min-h-[1em] break-words whitespace-pre-wrap outline-none [&_a]:text-accent [&_a]:underline [&_ul]:list-disc [&_ul]:pl-[1.25em] [&_ul]:text-left';

/**
 * The text editor of one item (BD3 T5). A `contenteditable` element the browser edits natively;
 * every `input` is read back as blocks and written into the item's `tx` fragment inside one store
 * transaction (`writeItemText`), so the board's undo manager tracks the text and a peer typing in
 * the same item merges. The DOM is only rebuilt from the document when it differs from it (a peer
 * or an undo changed the text), with the caret kept.
 *
 * Undo: typing is one undo step (the capture window), ended by leaving the editor. Cmd+Z in the
 * editor is the board's undo, not the browser's, so the two histories never fight.
 */
export function RichEditor({
  ui,
  id,
  className = '',
  style,
}: {
  ui: BoardUi;
  id: string;
  className?: string;
  style?: CSSProperties;
}) {
  const store = ui.session.store;
  const ref = useRef<HTMLDivElement>(null);
  const composing = useRef(false);
  // The document at the start of an IME composition (an encoded state), null outside one.
  const compositionBase = useRef<Uint8Array | null>(null);
  useStoreChange(store, 'doc');

  // Show the document's text; rebuild only when it differs from what the DOM holds.
  const showDocument = (): void => {
    const root = ref.current;
    if (!root || composing.current) return;
    const model = modelBlocks(store.doc, id);
    if (root.childNodes.length > 0 && blocksEqual(domToBlocks(root), model)) return;
    const caret = document.activeElement === root ? caretOffset(root) : undefined;
    blocksToDom(root, model);
    if (caret !== undefined) placeCaret(root, caret);
  };
  useLayoutEffect(showDocument);

  // Start editing: focus with the caret at the end, and make the typing a step of its own.
  useEffect(() => {
    const root = ref.current;
    if (!root) return;
    store.gestureEnd();
    root.focus({ preventScroll: true });
    placeCaret(root, Number.MAX_SAFE_INTEGER);
  }, [store]);

  const write = (base?: Uint8Array): void => {
    const root = ref.current;
    if (!root || composing.current) return;
    const blocks = domToBlocks(root);
    const model = modelBlocks(store.doc, id);
    if (base === undefined && blocksEqual(blocks, model)) return;
    if (!isTextWithinLimit(blocksLength(blocks))) {
      // Over the limit: the document keeps its text and the DOM goes back to it.
      blocksToDom(root, model);
      placeCaret(root, Number.MAX_SAFE_INTEGER);
      ui.options.notify?.('That is too much text for one item');
      return;
    }
    if (base === undefined) writeItemText(store, id, blocks);
    else writeItemTextSince(store, id, base, blocks);
  };

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>): void => {
    const mod = event.metaKey || event.ctrlKey;
    const key = event.key.toLowerCase();
    if (event.key === 'Escape') {
      event.preventDefault();
      ui.stopEditing();
      ref.current
        ?.closest<HTMLElement>('[data-slot="board-canvas"]')
        ?.focus({ preventScroll: true });
      return;
    }
    if (!mod || event.altKey) return;
    if (key === 'z' || key === 'y') {
      event.preventDefault();
      if (key === 'y' || event.shiftKey) store.redo();
      else store.undo();
    } else if (key === 'b') {
      event.preventDefault();
      execFormat('bold');
    } else if (key === 'i') {
      event.preventDefault();
      execFormat('italic');
    } else if (key === 'x' && event.shiftKey) {
      event.preventDefault();
      execFormat('strike');
    }
  };

  return (
    <div
      ref={ref}
      role="textbox"
      aria-multiline="true"
      aria-label="Item text"
      tabIndex={0}
      contentEditable
      suppressContentEditableWarning
      spellCheck
      data-edit={id}
      data-editing="true"
      data-bd-editor=""
      style={style}
      className={`bi-tx cursor-text select-text ${RICH_TEXT_CLASS} ${className}`}
      onInput={() => {
        write();
      }}
      onKeyDown={onKeyDown}
      onCompositionStart={() => {
        composing.current = true;
        compositionBase.current = Y.encodeStateAsUpdate(store.doc);
      }}
      onCompositionEnd={() => {
        composing.current = false;
        const base = compositionBase.current;
        compositionBase.current = null;
        write(base ?? undefined);
        // A peer's edit made meanwhile (or a composition that changed nothing) still has to show.
        showDocument();
      }}
      onBlur={(event) => {
        const next = event.relatedTarget;
        // Focus moving into the style toolbar or the menu does not end the editing.
        if (next instanceof Element && next.closest('[data-bd-ui]')) return;
        ui.stopEditing();
      }}
    />
  );
}
