import type { Editor, JSONContent } from '@tiptap/core';
import { act, render, screen, waitFor } from '@testing-library/react';
import { Awareness } from 'y-protocols/awareness';
import * as Y from 'yjs';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { createMemoryNetwork } from '../../testing/index.ts';
import type { NoteEditorHandle, TemplateBlock } from '../../types.ts';
import RichTextEditorImpl from '../RichTextEditorImpl.tsx';
import { editorIn, makeServices, typeText } from '../test-utils.tsx';

beforeAll(() => {
  const rect = { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect });
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
});

const SPEC: TemplateBlock[] = [
  { type: 'h2', text: 'Problem' },
  { type: 'p' },
  { type: 'h2', text: 'Goals' },
  { type: 'li' },
  { type: 'h2', text: 'Open questions' },
  { type: 'todo' },
];

/** A readable outline of the top-level blocks: `heading2:Problem`, `paragraph`, `bulletList`. */
function outline(editor: Editor): string[] {
  return editor.getJSON().content.map((node: JSONContent) => {
    const text = (node.content ?? []).map((c) => c.text ?? '').join('');
    const level = node.type === 'heading' ? String(node.attrs?.['level']) : '';
    return `${node.type ?? ''}${level}${text === '' ? '' : `:${text}`}`;
  });
}

const user = { id: 'u-maya', name: 'Maya' };

async function mountNote(extra: Record<string, unknown> = {}) {
  const onReady = vi.fn<(handle: NoteEditorHandle) => void>();
  const onEmptyChange = vi.fn<(empty: boolean) => void>();
  const view = render(
    <RichTextEditorImpl
      preset="note"
      onReady={onReady}
      onEmptyChange={onEmptyChange}
      services={makeServices()}
      {...extra}
    />,
  );
  await screen.findByRole('textbox');
  await waitFor(() => {
    expect(onReady).toHaveBeenCalledTimes(1);
  });
  const handle = onReady.mock.calls[0]?.[0] as NoteEditorHandle;
  return { ...view, handle, onReady, onEmptyChange, editor: editorIn(view.container) };
}

describe('the note editor handle', () => {
  it('onReady gives a handle; isEmpty follows the document', async () => {
    const { handle, editor } = await mountNote();
    expect(handle.isEmpty()).toBe(true);
    editor.commands.focus('end');
    act(() => {
      typeText(editor, 'hello');
    });
    expect(handle.isEmpty()).toBe(false);
  });

  it('onEmptyChange fires true on mount, then false after typing', async () => {
    const { editor, onEmptyChange } = await mountNote();
    expect(onEmptyChange.mock.calls).toEqual([[true]]);
    editor.commands.focus('end');
    act(() => {
      typeText(editor, 'x');
    });
    expect(onEmptyChange.mock.calls).toEqual([[true], [false]]);
    act(() => {
      typeText(editor, 'y');
    });
    expect(onEmptyChange).toHaveBeenCalledTimes(2);
  });

  it('applyTemplate keeps the empty writing slots and puts the caret under "Problem"', async () => {
    const { handle, editor } = await mountNote();
    let applied = false;
    act(() => {
      applied = handle.applyTemplate(SPEC);
    });
    expect(applied).toBe(true);
    expect(outline(editor)).toEqual([
      'heading2:Problem',
      'paragraph',
      'heading2:Goals',
      'bulletList',
      'heading2:Open questions',
      'taskList',
      'paragraph', // the trailing node the schema keeps after a list
    ]);
    const { $from } = editor.state.selection;
    expect($from.parent.type.name).toBe('paragraph');
    expect($from.parent.content.size).toBe(0);
    expect(editor.state.doc.child(0).textContent).toBe('Problem');
    expect($from.index(0)).toBe(1);
  });

  it('merges consecutive list items into one list and supports every block type', async () => {
    const { handle, editor } = await mountNote();
    act(() => {
      handle.applyTemplate([
        { type: 'h1', text: 'A' },
        { type: 'h3', text: 'B' },
        { type: 'li', text: 'one' },
        { type: 'li', text: 'two' },
        { type: 'ol', text: 'three' },
        { type: 'quote', text: 'q' },
        { type: 'callout', text: 'c' },
        { type: 'hr' },
        { type: 'p', text: 'end' },
      ]);
    });
    expect(outline(editor)).toEqual([
      'heading1:A',
      'heading3:B',
      'bulletList',
      'orderedList',
      'blockquote',
      'callout',
      'horizontalRule',
      'paragraph:end',
    ]);
    expect(editor.state.doc.child(2).childCount).toBe(2);
  });

  it('a successful apply undoes in one step', async () => {
    const { handle, editor } = await mountNote();
    act(() => {
      handle.applyTemplate(SPEC);
    });
    act(() => {
      editor.commands.undo();
    });
    expect(handle.isEmpty()).toBe(true);
  });

  it('refuses, changing nothing, when the document is not empty', async () => {
    const { handle, editor } = await mountNote();
    editor.commands.focus('end');
    act(() => {
      typeText(editor, 'text');
    });
    expect(handle.applyTemplate(SPEC)).toBe(false);
    expect(outline(editor)).toEqual(['paragraph:text']);
  });

  it('refuses when read-only', async () => {
    const { handle, editor } = await mountNote({ readOnly: true });
    expect(handle.applyTemplate(SPEC)).toBe(false);
    expect(handle.isEmpty()).toBe(true);
    expect(outline(editor)).toEqual(['paragraph']);
  });

  it('refuses after the editor is destroyed', async () => {
    const { handle, unmount } = await mountNote();
    unmount();
    expect(handle.applyTemplate(SPEC)).toBe(false);
    expect(handle.isEmpty()).toBe(false);
  });

  it('refuses while a collaborative editor has not synced, then works', async () => {
    const net = createMemoryNetwork({ delivery: 'manual' });
    const onReady = vi.fn<(handle: NoteEditorHandle) => void>();
    const { container } = render(
      <RichTextEditorImpl
        preset="note"
        collab={{ docRef: 'N-1', connect: net.connect, user }}
        onReady={onReady}
        services={makeServices()}
      />,
    );
    await screen.findByRole('textbox');
    await waitFor(() => {
      expect(onReady).toHaveBeenCalled();
    });
    const handle = onReady.mock.calls[0]?.[0] as NoteEditorHandle;
    const editor = editorIn(container);
    expect(handle.applyTemplate(SPEC)).toBe(false);
    expect(outline(editor)).toEqual(['paragraph']);
    act(() => {
      net.flush();
    });
    await waitFor(() => {
      expect(editor.isEditable).toBe(true);
    });
    let applied = false;
    act(() => {
      applied = handle.applyTemplate(SPEC);
    });
    expect(applied).toBe(true);
    expect(outline(editor)[0]).toBe('heading2:Problem');
  });

  it('refuses after a content error made the editor read-only', async () => {
    const net = createMemoryNetwork();
    const serverDoc = new Y.Doc();
    serverDoc.getXmlFragment('default').insert(0, [new Y.XmlElement('futureNode')]);
    const server = net.connect({
      docRef: 'N-1',
      doc: serverDoc,
      awareness: new Awareness(serverDoc),
    });
    const onReady = vi.fn<(handle: NoteEditorHandle) => void>();
    render(
      <RichTextEditorImpl
        preset="note"
        collab={{ docRef: 'N-1', connect: net.connect, user }}
        onReady={onReady}
        services={makeServices()}
      />,
    );
    await screen.findByRole('alert');
    await waitFor(() => {
      expect(onReady).toHaveBeenCalled();
    });
    const handle = onReady.mock.calls[0]?.[0] as NoteEditorHandle;
    expect(handle.applyTemplate(SPEC)).toBe(false);
    server.destroy();
  });
});

describe('per-block placeholders and the toolbar', () => {
  const hint = 'Type ‘/’ for commands, ‘[[’ to link a task, meeting, test or company';

  const placeholderOf = (editor: Editor, index: number): string | null => {
    const block = editor.view.dom.children[index];
    const empty = block?.matches('[data-placeholder]')
      ? block
      : block?.querySelector('[data-placeholder]');
    return empty?.getAttribute('data-placeholder') ?? null;
  };

  it('shows the command hint in an empty paragraph', async () => {
    const { editor } = await mountNote();
    editor.commands.focus('end');
    await waitFor(() => {
      expect(placeholderOf(editor, 0)).toBe(hint);
    });
  });

  it.each([
    ['h2', 'Heading 2'],
    ['li', 'List'],
    ['ol', 'List'],
    ['todo', 'To-do'],
    ['quote', 'Quote'],
    ['callout', 'Callout'],
  ] as const)('shows the hint for an empty %s block', async (type, text) => {
    const { handle, editor } = await mountNote();
    act(() => {
      handle.applyTemplate([{ type }]);
    });
    await waitFor(() => {
      const found = editor.view.dom.querySelector('[data-placeholder]');
      expect(found?.getAttribute('data-placeholder')).toBe(text);
    });
  });

  it('shows "Code" in an empty code block', async () => {
    const { editor } = await mountNote();
    editor.commands.focus('end');
    act(() => {
      editor.commands.setCodeBlock();
    });
    await waitFor(() => {
      expect(
        editor.view.dom.querySelector('[data-placeholder]')?.getAttribute('data-placeholder'),
      ).toBe('Code');
    });
  });

  it('renders no formatting dock for note, while description still has one', async () => {
    const note = await mountNote();
    expect(screen.queryByRole('group', { name: 'Formatting' })).toBeNull();
    note.unmount();
    render(<RichTextEditorImpl preset="description" services={makeServices()} />);
    await screen.findByRole('textbox');
    expect(screen.getByRole('group', { name: 'Formatting' })).toBeInTheDocument();
  });
});
