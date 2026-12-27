import { getRichText, patchRichText, type TextBlock } from '@wrapt/board-engine';
import * as Y from 'yjs';
import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ItemLayer } from '../ItemLayer';
import { fakeUi, itemId, makeBoardStore } from '../test-support';
import { BoardUiContext } from '../ui-hooks';
import { ItemText } from '../items/ItemText';
import { boardItem } from '../test-support';
import { RichEditor } from './RichEditor';
import { execFormat } from './format';
import { itemFragment, writeItemText } from './write';

afterEach(() => {
  vi.restoreAllMocks();
  window.getSelection()?.removeAllRanges();
});

function firstText(root: Node): Text {
  const node = document.createTreeWalker(root, NodeFilter.SHOW_TEXT).nextNode();
  if (!(node instanceof Text)) throw new Error('no text node');
  return node;
}

function selectRange(start: Node, from: number, end: Node, to: number): void {
  const range = document.createRange();
  range.setStart(start, from);
  range.setEnd(end, to);
  const selection = window.getSelection();
  selection?.removeAllRanges();
  selection?.addRange(range);
}

function setup(text = 'hello') {
  const store = makeBoardStore([{ n: 1, x: 0, y: 0, text }]);
  const ui = fakeUi(store);
  ui.startEditing(itemId(1));
  const view = render(<RichEditor ui={ui} id={itemId(1)} />);
  const editor = screen.getByRole('textbox', { name: 'Item text' });
  return { store, ui, editor, ...view };
}

const blocksOf = (store: ReturnType<typeof makeBoardStore>): TextBlock[] => {
  const fragment = itemFragment(store.doc, itemId(1));
  return fragment ? getRichText(fragment) : [];
};

describe('the item text editor (BD3 T5)', () => {
  it('shows the item text, takes the focus and marks itself as the editor', () => {
    const { editor } = setup('hello');
    expect(editor).toHaveTextContent('hello');
    expect(editor).toHaveFocus();
    expect(editor).toHaveAttribute('contenteditable', 'true');
    expect(editor).toHaveAttribute('data-bd-editor');
    expect(editor).toHaveClass('bi-tx');
  });

  it('writes typing into the item fragment', () => {
    const { store, editor } = setup('hello');
    editor.innerHTML = '<div>hello world</div>';
    fireEvent.input(editor);
    expect(store.item(itemId(1))?.text).toBe('hello world');
  });

  it('makes a paragraph of each line', () => {
    const { store, editor } = setup('a');
    editor.innerHTML = '<div>a</div><div>b</div><div><br></div>';
    fireEvent.input(editor);
    expect(store.item(itemId(1))?.text).toBe('a\nb\n');
    expect(blocksOf(store)).toHaveLength(3);
  });

  it('keeps bold, italic, strike, links and lists as marks and blocks', () => {
    const { store, editor } = setup('x');
    editor.innerHTML =
      '<div><b>bold</b> <i>it</i> <s>st</s> <a href="https://example.com/a">link</a></div><ul><li>one</li><li>two</li></ul>';
    fireEvent.input(editor);
    expect(blocksOf(store)).toEqual([
      {
        kind: 'paragraph',
        content: [
          { kind: 'text', text: 'bold', marks: { bold: true } },
          { kind: 'text', text: ' ' },
          { kind: 'text', text: 'it', marks: { italic: true } },
          { kind: 'text', text: ' ' },
          { kind: 'text', text: 'st', marks: { strike: true } },
          { kind: 'text', text: ' ' },
          { kind: 'text', text: 'link', marks: { link: 'https://example.com/a' } },
        ],
      },
      {
        kind: 'bulletList',
        items: [[{ kind: 'text', text: 'one' }], [{ kind: 'text', text: 'two' }]],
      },
    ]);
  });

  it('rebuilds the DOM when someone else changes the text, and not when it is the same', () => {
    const { store, editor } = setup('hello');
    editor.innerHTML = '<div>hello!</div>';
    fireEvent.input(editor);
    const typed = editor.firstElementChild;
    // The write the typing caused does not rebuild the editor's DOM.
    expect(editor.firstElementChild).toBe(typed);
    act(() => {
      writeItemText(store, itemId(1), [
        { kind: 'paragraph', content: [{ kind: 'text', text: 'from Tom', marks: { bold: true } }] },
      ]);
    });
    expect(editor.querySelector('strong')?.textContent).toBe('from Tom');
  });

  it('keeps a peer edit made while an IME composition is running', () => {
    const { store, editor } = setup('hello');
    fireEvent.compositionStart(editor);
    // A peer prepends text while the composition is open: the DOM is left alone meanwhile.
    const peer = new Y.Doc();
    Y.applyUpdate(peer, Y.encodeStateAsUpdate(store.doc));
    const peerFragment = itemFragment(peer, itemId(1));
    if (!peerFragment) throw new Error('no fragment');
    patchRichText(peerFragment, [
      { kind: 'paragraph', content: [{ kind: 'text', text: 'PEER hello' }] },
    ]);
    act(() => {
      Y.applyUpdate(store.doc, Y.encodeStateAsUpdate(peer, Y.encodeStateVector(store.doc)), 'peer');
    });
    expect(editor).toHaveTextContent('hello');
    // The composition ends with the text the DOM had at its start plus the composed character.
    editor.innerHTML = '<div>helloX</div>';
    fireEvent.input(editor);
    fireEvent.compositionEnd(editor);
    expect(store.item(itemId(1))?.text).toBe('PEER helloX');
    expect(editor).toHaveTextContent('PEER helloX');
  });

  it('puts back the document text when the typing is over the limit', () => {
    const notify = vi.fn();
    const store = makeBoardStore([{ n: 1, x: 0, y: 0, text: 'ok' }]);
    const ui = fakeUi(store, { notify });
    render(<RichEditor ui={ui} id={itemId(1)} />);
    const editor = screen.getByRole('textbox', { name: 'Item text' });
    editor.innerHTML = `<div>${'x'.repeat(20_001)}</div>`;
    fireEvent.input(editor);
    expect(store.item(itemId(1))?.text).toBe('ok');
    expect(editor).toHaveTextContent('ok');
    expect(notify).toHaveBeenCalled();
  });

  it('ends editing and the undo step on blur, but not when focus goes to the toolbar', () => {
    const { ui, editor, store } = setup('hello');
    const gestureEnd = vi.spyOn(store, 'gestureEnd');
    const toolbar = document.createElement('div');
    toolbar.setAttribute('data-bd-ui', '');
    const button = document.createElement('button');
    toolbar.append(button);
    document.body.append(toolbar);
    fireEvent.blur(editor, { relatedTarget: button });
    expect(ui.state.get().editingId).toBe(itemId(1));
    fireEvent.blur(editor);
    expect(ui.state.get().editingId).toBeNull();
    expect(gestureEnd).toHaveBeenCalled();
    toolbar.remove();
  });

  it('ends editing on Escape', () => {
    const { ui, editor } = setup('hello');
    fireEvent.keyDown(editor, { key: 'Escape' });
    expect(ui.state.get().editingId).toBeNull();
  });

  it('runs the board undo and redo on Cmd+Z and Shift+Cmd+Z, not the browser one', () => {
    const { store, editor } = setup('hello');
    editor.innerHTML = '<div>hello there</div>';
    fireEvent.input(editor);
    expect(store.item(itemId(1))?.text).toBe('hello there');
    fireEvent.keyDown(editor, { key: 'z', metaKey: true });
    expect(store.item(itemId(1))?.text).toBe('hello');
    expect(editor).toHaveTextContent('hello');
    expect(editor.textContent).not.toContain('there');
    fireEvent.keyDown(editor, { key: 'z', metaKey: true, shiftKey: true });
    expect(store.item(itemId(1))?.text).toBe('hello there');
  });

  it('applies bold, italic and strike on the shortcuts to the selected text', () => {
    const { editor } = setup('hello');
    editor.innerHTML = '<div>hello</div>';
    const text = firstText(editor);
    selectRange(text, 0, text, 5);
    fireEvent.keyDown(editor, { key: 'b', metaKey: true });
    expect(editor.innerHTML).toBe('<div><strong>hello</strong></div>');
    const bold = firstText(editor);
    selectRange(bold, 0, bold, 5);
    fireEvent.keyDown(editor, { key: 'i', ctrlKey: true });
    expect(editor.innerHTML).toBe('<div><strong><em>hello</em></strong></div>');
    const both = firstText(editor);
    selectRange(both, 0, both, 5);
    fireEvent.keyDown(editor, { key: 'x', metaKey: true, shiftKey: true });
    expect(editor.querySelector('s')).not.toBeNull();
  });
});

describe('execFormat', () => {
  function editorWith(html: string): HTMLElement {
    const editor = document.createElement('div');
    editor.setAttribute('data-bd-editor', '');
    editor.innerHTML = html;
    document.body.append(editor);
    return editor;
  }
  afterEach(() => {
    for (const editor of document.querySelectorAll('[data-bd-editor]')) editor.remove();
  });

  it('does nothing without a selection inside an editor, and for a mark on a caret', () => {
    const editor = editorWith('<div>hello</div>');
    expect(execFormat('bold')).toBe(false);
    const text = firstText(editor);
    selectRange(text, 2, text, 2);
    expect(execFormat('bold')).toBe(false);
    const outside = document.createElement('p');
    outside.textContent = 'outside';
    document.body.append(outside);
    selectRange(firstText(outside), 0, firstText(outside), 3);
    expect(execFormat('bold')).toBe(false);
    outside.remove();
    expect(editor.innerHTML).toBe('<div>hello</div>');
  });

  it('marks part of a text, takes the mark off again and fires input', () => {
    const editor = editorWith('<div>hello world</div>');
    const onInput = vi.fn();
    editor.addEventListener('input', onInput);
    const text = firstText(editor);
    selectRange(text, 0, text, 5);
    expect(execFormat('bold')).toBe(true);
    expect(editor.innerHTML).toBe('<div><strong>hello</strong> world</div>');
    expect(onInput).toHaveBeenCalledTimes(1);
    expect(execFormat('bold')).toBe(true);
    expect(editor.innerHTML).toBe('<div>hello world</div>');
  });

  it('takes a mark off only the selected part of a marked text', () => {
    const editor = editorWith('<div><strong>hello world</strong></div>');
    const text = firstText(editor);
    selectRange(text, 6, text, 11);
    expect(execFormat('bold')).toBe(true);
    expect(editor.innerHTML).toBe('<div><strong>hello </strong>world</div>');
  });

  it('links the selected text and unlinks it', () => {
    const editor = editorWith('<div>go there now</div>');
    const text = firstText(editor);
    selectRange(text, 3, text, 8);
    expect(execFormat('link', 'https://example.com/a')).toBe(true);
    expect(editor.querySelector('a')?.getAttribute('href')).toBe('https://example.com/a');
    expect(editor.querySelector('a')?.textContent).toBe('there');
    expect(execFormat('link')).toBe(false);
    expect(execFormat('unlink')).toBe(true);
    expect(editor.querySelector('a')).toBeNull();
    expect(editor.textContent).toBe('go there now');
  });

  it('turns the selected lines into one bullet list and back', () => {
    const editor = editorWith('<div>one</div><div>two</div><div>three</div>');
    const lineText = (index: number): Text => {
      const line = editor.children.item(index);
      if (!line) throw new Error('no line');
      return firstText(line);
    };
    selectRange(lineText(0), 0, lineText(1), 3);
    expect(execFormat('list')).toBe(true);
    expect(editor.innerHTML).toBe('<ul><li>one</li><li>two</li></ul><div>three</div>');
    expect(execFormat('list')).toBe(true);
    expect(editor.innerHTML).toBe('<div>one</div><div>two</div><div>three</div>');
  });
});

describe('ItemText', () => {
  it('shows the fragment as rich text and the plain text without a board', () => {
    const store = makeBoardStore([{ n: 1, x: 0, y: 0, text: 'plain' }]);
    const ui = fakeUi(store);
    act(() => {
      writeItemText(store, itemId(1), [
        {
          kind: 'paragraph',
          content: [
            { kind: 'text', text: 'a ' },
            { kind: 'text', text: 'bold', marks: { bold: true } },
          ],
        },
        { kind: 'bulletList', items: [[{ kind: 'text', text: 'item' }]] },
      ]);
    });
    const item = store.item(itemId(1));
    if (!item) throw new Error('no item');
    const { container, rerender } = render(
      <BoardUiContext value={ui}>
        <ItemText item={item} editing={false} />
      </BoardUiContext>,
    );
    expect(container.querySelector('strong')?.textContent).toBe('bold');
    expect(container.querySelector('ul li')?.textContent).toBe('item');
    rerender(<ItemText item={boardItem({ t: 'sticky', text: 'solo' })} editing={false} />);
    expect(container.querySelector('.bi-tx')?.textContent).toBe('solo');
  });

  it('does not follow a link on a plain click (that selects the item)', () => {
    const store = makeBoardStore([{ n: 1, x: 0, y: 0, text: 'x' }]);
    const ui = fakeUi(store);
    act(() => {
      writeItemText(store, itemId(1), [
        {
          kind: 'paragraph',
          content: [{ kind: 'text', text: 'site', marks: { link: 'https://example.com/a' } }],
        },
      ]);
    });
    const item = store.item(itemId(1));
    if (!item) throw new Error('no item');
    render(
      <BoardUiContext value={ui}>
        <ItemText item={item} editing={false} />
      </BoardUiContext>,
    );
    const link = screen.getByRole('link', { name: 'site' });
    expect(fireEvent.click(link)).toBe(false);
    expect(link).toHaveAttribute('rel', 'noopener noreferrer');
    expect(link).toHaveAttribute('target', '_blank');
  });

  it('does not edit for a read-only person or a locked item', () => {
    const store = makeBoardStore([{ n: 1, x: 0, y: 0, text: 'x', lock: true }]);
    const ui = fakeUi(store);
    ui.startEditing(itemId(1));
    expect(ui.state.get().editingId).toBeNull();
    const readOnly = fakeUi(makeBoardStore([{ n: 1, x: 0, y: 0 }]), {}, true);
    readOnly.startEditing(itemId(1));
    expect(readOnly.state.get().editingId).toBeNull();
  });

  it('is mounted by the item layer while editing', () => {
    const store = makeBoardStore([{ n: 1, x: 0, y: 0, text: 'x' }]);
    const ui = fakeUi(store);
    ui.startEditing(itemId(1));
    const { container } = render(<ItemLayer ui={ui} ids={[itemId(1)]} />);
    expect(container.querySelector('[data-bd-editor]')).not.toBeNull();
  });
});
