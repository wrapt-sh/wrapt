import type { Editor, JSONContent } from '@tiptap/core';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import type { NoteActions } from '../../types.ts';
import RichTextEditorImpl from '../RichTextEditorImpl.tsx';
import { editorIn, makeServices, press as rawPress, typeText, type Key } from '../test-utils.tsx';
import type { SlashStore } from './slash-menu.ts';

beforeAll(() => {
  const rect = { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect });
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
});

const DOWN: Key = { key: 'ArrowDown', keyCode: 40 };
const ENTER: Key = { key: 'Enter', keyCode: 13 };
const ESC: Key = { key: 'Escape', keyCode: 27 };

function press(editor: Editor, key: Key): boolean {
  let handled = false;
  act(() => {
    handled = rawPress(editor, key);
  });
  return handled;
}

function type(editor: Editor, text: string): void {
  act(() => {
    typeText(editor, text);
  });
}

const CHILD: NoteActions = { createChildPage: () => Promise.resolve({ key: 'N-9', title: 'Sub' }) };

async function mount(noteActions: NoteActions | null = CHILD) {
  const view = render(
    <RichTextEditorImpl
      preset="note"
      services={makeServices()}
      {...(noteActions === null ? {} : { noteActions })}
    />,
  );
  await screen.findByRole('textbox');
  const editor = editorIn(view.container);
  editor.commands.focus('end');
  return { ...view, editor };
}

const menu = (): HTMLElement => screen.getByRole('listbox', { name: 'Blocks' });
const noMenu = (): void => {
  expect(screen.queryByRole('listbox', { name: 'Blocks' })).toBeNull();
};
const labels = (): string[] =>
  within(menu())
    .getAllByRole('option')
    .map((o) => o.querySelector('.sl-label')?.textContent as string);
const blocks = (editor: Editor): JSONContent[] => editor.getJSON().content;
const storeOf = (editor: Editor): SlashStore =>
  (editor.storage as unknown as { wraptSlash: { store: SlashStore } }).wraptSlash.store;

describe('the slash menu', () => {
  it('opens on "/" in an empty paragraph with the groups in order and the footer', async () => {
    const { editor } = await mount();
    type(editor, '/');
    const groups = Array.from(menu().querySelectorAll('.sl-h')).map((h) => h.textContent);
    expect(groups).toEqual(['Basic blocks', 'Lists', 'Wrapt', 'Media', 'Advanced']);
    expect(labels()).toEqual([
      'Text',
      'Heading 1',
      'Heading 2',
      'Heading 3',
      'Quote',
      'Callout',
      'Divider',
      'Bulleted list',
      'Numbered list',
      'To-do list',
      'Link a task, meeting, test or company',
      'Task, page or test card',
      'Sub-page',
      'Code',
      'Toggle list',
      'Table',
    ]);
    const frame = menu().closest('.slash') as HTMLElement;
    expect(frame).toHaveTextContent('Close menu');
    expect(frame.querySelector('.sl-foot .kb')).toHaveTextContent('esc');
    expect(menu().querySelector('.sl-it.sel')).toHaveTextContent('Text');
  });

  it('hides Sub-page without the action', async () => {
    const { editor } = await mount(null);
    type(editor, '/');
    expect(labels()).not.toContain('Sub-page');
  });

  it('shows the Markdown shortcuts on the right', async () => {
    const { editor } = await mount();
    type(editor, '/');
    const shortcuts = Array.from(menu().querySelectorAll('.sl-it .kb')).map((k) => k.textContent);
    expect(shortcuts).toEqual(['#', '##', '###', '>', '---', '-', '1.', '[]', '[[', '```']);
  });

  it('filters by what follows the slash', async () => {
    const { editor } = await mount();
    type(editor, '/head');
    expect(labels()).toEqual(['Heading 1', 'Heading 2', 'Heading 3']);
  });

  it('ArrowDown then Enter turns the block into Heading 2 and removes the query', async () => {
    const { editor } = await mount();
    type(editor, '/head');
    press(editor, DOWN);
    press(editor, ENTER);
    expect(blocks(editor)[0]).toMatchObject({ type: 'heading', attrs: { level: 2 } });
    expect(blocks(editor)[0]?.content).toBeUndefined();
    noMenu();
  });

  it('keeps the selected row while typing narrows the list', async () => {
    const { editor } = await mount();
    type(editor, '/h');
    press(editor, DOWN);
    expect(menu().querySelector('.sl-it.sel .sl-label')?.textContent).toBe('Heading 2');
    type(editor, 'e');
    expect(menu().querySelector('.sl-it.sel .sl-label')?.textContent).toBe('Heading 2');
  });

  it('Escape closes the menu and keeps the text', async () => {
    const { editor } = await mount();
    type(editor, '/head');
    expect(press(editor, ESC)).toBe(true);
    noMenu();
    expect(editor.getText()).toBe('/head');
  });

  it('does not open after other text', async () => {
    const { editor } = await mount();
    type(editor, 'a/');
    noMenu();
    editor.commands.clearContent();
    type(editor, '/a b');
    noMenu();
  });

  it('closes on a click outside', async () => {
    const { editor } = await mount();
    type(editor, '/');
    menu();
    fireEvent.mouseDown(document.body);
    noMenu();
  });

  it('says so when nothing matches', async () => {
    const { editor } = await mount();
    type(editor, '/zzz');
    expect(screen.getByText('No blocks match')).toBeInTheDocument();
    expect(screen.queryAllByRole('option')).toHaveLength(0);
  });

  it('a click chooses a row', async () => {
    const { editor } = await mount();
    type(editor, '/');
    fireEvent.click(within(menu()).getByRole('option', { name: /Quote/ }));
    expect(blocks(editor)[0]?.type).toBe('blockquote');
    expect(editor.state.doc.textContent).toBe('');
  });

  it.each([
    ['# ', { type: 'heading', attrs: { level: 1 } }],
    ['## ', { type: 'heading', attrs: { level: 2 } }],
    ['### ', { type: 'heading', attrs: { level: 3 } }],
    ['> ', { type: 'blockquote' }],
    ['- ', { type: 'bulletList' }],
    ['1. ', { type: 'orderedList' }],
    ['[] ', { type: 'taskList' }],
    ['``` ', { type: 'codeBlock' }],
    ['---', { type: 'horizontalRule' }],
  ] as const)('the shortcut %j still works', async (typed, expected) => {
    const { editor } = await mount();
    type(editor, typed);
    expect(blocks(editor)[0]).toMatchObject(expected);
  });

  it.each([
    ['text', 'Text', 'paragraph'],
    ['callout', 'Callout', 'callout'],
    ['bulleted', 'Bulleted list', 'bulletList'],
    ['numbered', 'Numbered list', 'orderedList'],
    ['to-do', 'To-do list', 'taskList'],
    ['code', 'Code', 'codeBlock'],
    ['toggle', 'Toggle list', 'details'],
    ['table', 'Table', 'table'],
  ])('/%s makes a %s block', async (query, label, type) => {
    const { editor } = await mount();
    type_(editor, `/${query}`);
    fireEvent.click(within(menu()).getByRole('option', { name: new RegExp(label) }));
    expect(blocks(editor)[0]?.type).toBe(type);
  });

  it('Divider inserts a rule and a paragraph after it, with the caret there', async () => {
    const { editor } = await mount();
    type(editor, '/div');
    press(editor, ENTER);
    expect(blocks(editor).map((b) => b.type)).toEqual(['horizontalRule', 'paragraph']);
    expect(editor.state.selection.$from.parent.type.name).toBe('paragraph');
    expect(editor.state.selection.$from.before()).toBe(editor.state.doc.child(0).nodeSize);
  });

  it('"Link a task…" leaves "[[" for the picker', async () => {
    const { editor } = await mount();
    type(editor, '/link');
    press(editor, ENTER);
    expect(editor.getText()).toBe('[[');
    expect(blocks(editor)[0]?.type).toBe('paragraph');
  });

  it('Sub-page calls createChildPage and inserts a childPage with the returned key', async () => {
    const createChildPage = vi.fn(() => Promise.resolve({ key: 'N-9', title: 'Sub' }));
    const { editor } = await mount({ createChildPage });
    type(editor, '/sub');
    press(editor, ENTER);
    await waitFor(() => {
      expect(blocks(editor)[0]).toMatchObject({ type: 'childPage', attrs: { note_id: 'N-9' } });
    });
    expect(createChildPage).toHaveBeenCalledTimes(1);
  });

  it('Sub-page inserts nothing when no page was created', async () => {
    const createChildPage = vi.fn(() => Promise.resolve(null));
    const { editor } = await mount({ createChildPage });
    type(editor, '/sub');
    press(editor, ENTER);
    await act(async () => {
      await Promise.resolve();
    });
    expect(blocks(editor).map((b) => b.type)).toEqual(['paragraph']);
  });
});

/** Types without wrapping in `act` twice. */
function type_(editor: Editor, text: string): void {
  type(editor, text);
}

describe('turn into', () => {
  const doc = (content: JSONContent[]): JSONContent => ({
    type: 'doc',
    content: [{ type: 'paragraph', content }],
  });

  async function open(content: JSONContent[]) {
    const { editor, ...rest } = await mount();
    act(() => {
      editor.commands.setContent(doc(content));
      editor.commands.setTextSelection({ from: 1, to: editor.state.doc.content.size - 1 });
    });
    act(() => {
      storeOf(editor).openTurnInto();
    });
    await screen.findByRole('listbox', { name: 'Blocks' });
    return { editor, ...rest };
  }

  it('lists only the text kinds', async () => {
    await open([{ type: 'text', text: 'hello' }]);
    expect(labels()).toEqual([
      'Text',
      'Heading 1',
      'Heading 2',
      'Heading 3',
      'Quote',
      'Callout',
      'Bulleted list',
      'Numbered list',
      'To-do list',
      'Code',
    ]);
  });

  it('keeps bold text when turning a paragraph into a quote', async () => {
    const { editor } = await open([
      { type: 'text', text: 'bold words', marks: [{ type: 'bold' }] },
    ]);
    fireEvent.click(within(menu()).getByRole('option', { name: /Quote/ }));
    expect(blocks(editor)[0]).toMatchObject({
      type: 'blockquote',
      content: [{ type: 'paragraph', content: [{ type: 'text', marks: [{ type: 'bold' }] }] }],
    });
    noMenu();
  });

  it('turns marks, a chip and a mention into plain text in a code block', async () => {
    const { editor } = await open([
      { type: 'text', text: 'see ' },
      { type: 'text', text: 'this', marks: [{ type: 'bold' }] },
      { type: 'text', text: ' ' },
      { type: 'entityRef', attrs: { ref: 'T-205', label: null } },
      { type: 'text', text: ' by ' },
      { type: 'mention', attrs: { handle: 'maya', user_id: null } },
    ]);
    fireEvent.click(within(menu()).getByRole('option', { name: /Code/ }));
    expect(blocks(editor)[0]?.type).toBe('codeBlock');
    expect(blocks(editor)[0]?.content).toEqual([
      { type: 'text', text: 'see this [[T-205]] by @maya' },
    ]);
  });

  it('Escape closes it', async () => {
    const { editor } = await open([{ type: 'text', text: 'hello' }]);
    press(editor, ESC);
    noMenu();
    expect(editor.getText()).toBe('hello');
  });
});

describe('context: what fits where the block sits', () => {
  const cell = (text: string): JSONContent => ({
    type: 'tableCell',
    content: [{ type: 'paragraph', content: text === '' ? [] : [{ type: 'text', text }] }],
  });
  const table = (): JSONContent => ({
    type: 'doc',
    content: [
      { type: 'table', content: [{ type: 'tableRow', content: [cell('one'), cell('two')] }] },
    ],
  });
  /** The table's structure: one table, one row, two cells, each with one paragraph. */
  const shape = (editor: Editor): unknown =>
    blocks(editor).map((b) => [
      b.type,
      (b.content ?? []).map((row) =>
        (row.content ?? []).map((c) => [c.type, (c.content ?? []).map((x) => x.type)]),
      ),
    ]);
  const ALL = [
    'p',
    'h1',
    'h2',
    'h3',
    'quote',
    'callout',
    'hr',
    'li',
    'ol',
    'todo',
    'ref',
    'card',
    'child',
    'code',
    'image',
    'file',
    'toggle',
    'table',
  ] as const;

  async function inCell() {
    const view = await mount();
    act(() => {
      view.editor.commands.setContent(table());
      // Inside "one": doc 0, table 1, row 2, cell 3, paragraph 4, text from 5.
      view.editor.commands.setTextSelection({ from: 5, to: 8 });
    });
    return view;
  }

  it('turn-into in a cell offers only what a cell holds', async () => {
    const { editor } = await inCell();
    act(() => {
      storeOf(editor).openTurnInto();
    });
    expect(labels()).toEqual(['Text']);
  });

  it('insert in a cell does not offer blocks a cell cannot hold', async () => {
    const { editor } = await mount();
    act(() => {
      editor.commands.setContent({
        type: 'doc',
        content: [
          { type: 'table', content: [{ type: 'tableRow', content: [cell(''), cell('two')] }] },
        ],
      });
      editor.commands.setTextSelection(4);
    });
    act(() => {
      editor.commands.insertContent('/');
    });
    const offered = labels();
    expect(offered).toContain('Text');
    expect(offered).not.toContain('Code');
    expect(offered).not.toContain('Divider');
    expect(offered).not.toContain('Table');
    expect(offered).not.toContain('Quote');
    expect(offered).not.toContain('Sub-page');
  });

  it.each(ALL)('running %s with the caret in a cell leaves the table intact', async (kind) => {
    const { editor } = await inCell();
    const before = shape(editor);
    const count = blocks(editor).length;
    act(() => {
      storeOf(editor).openTurnInto();
    });
    act(() => {
      storeOf(editor).run(kind);
    });
    expect(shape(editor)).toEqual(before);
    expect(blocks(editor)).toHaveLength(count);
    expect(blocks(editor)[0]?.content).toHaveLength(1);
    expect(blocks(editor)[0]?.content?.[0]?.content).toHaveLength(2);
  });

  it('outside a table every kind still applies (a list item turns into a heading)', async () => {
    const { editor } = await mount();
    act(() => {
      editor.commands.setContent({
        type: 'doc',
        content: [
          {
            type: 'bulletList',
            content: [
              {
                type: 'listItem',
                content: [{ type: 'paragraph', content: [{ type: 'text', text: 'x' }] }],
              },
            ],
          },
        ],
      });
      editor.commands.setTextSelection(4);
    });
    act(() => {
      storeOf(editor).openTurnInto();
    });
    expect(labels()).toContain('Heading 1');
    expect(labels()).toContain('Code');
    act(() => {
      storeOf(editor).run('h1');
    });
    expect(blocks(editor)[0]?.type).toBe('heading');
  });
});

describe('Sub-page insertion keeps its anchor', () => {
  function deferred() {
    let resolve!: (v: { key: string; title: string } | null) => void;
    const promise = new Promise<{ key: string; title: string } | null>((r) => {
      resolve = r;
    });
    return { promise, resolve };
  }
  const para = (text: string): JSONContent => ({
    type: 'paragraph',
    content: text === '' ? [] : [{ type: 'text', text }],
  });
  const types = (editor: Editor): (string | undefined)[] => blocks(editor).map((b) => b.type);

  async function start(texts: string[]) {
    const d = deferred();
    const view = await mount({ createChildPage: () => d.promise });
    act(() => {
      view.editor.commands.setContent({ type: 'doc', content: texts.map(para) });
      // The caret goes in the first (empty) paragraph and the slash command runs there.
      view.editor.commands.setTextSelection(1);
      view.editor.commands.insertContent('/sub');
    });
    press(view.editor, ENTER);
    return { ...view, d };
  }

  it('lands at the original block after the caret moved to a later paragraph', async () => {
    const { editor, d } = await start(['', 'second', 'third']);
    act(() => {
      editor.commands.focus('end');
    });
    await act(async () => {
      d.resolve({ key: 'N-9', title: 'Sub' });
      await d.promise;
    });
    expect(types(editor)).toEqual(['childPage', 'paragraph', 'paragraph']);
    expect(blocks(editor)[1]?.content?.[0]?.text).toBe('second');
  });

  it('lands at the original block after text was added before it', async () => {
    const { editor, d } = await start(['', 'second']);
    // The anchor is the first paragraph: put a new block before it.
    act(() => {
      editor.commands.insertContentAt(0, {
        type: 'paragraph',
        content: [{ type: 'text', text: 'top' }],
      });
    });
    await act(async () => {
      d.resolve({ key: 'N-9', title: 'Sub' });
      await d.promise;
    });
    expect(types(editor)).toEqual(['paragraph', 'childPage', 'paragraph']);
    expect(blocks(editor)[0]?.content?.[0]?.text).toBe('top');
  });

  it('inserts nothing, and does not throw, when the anchor block was deleted', async () => {
    const { editor, d } = await start(['', 'second']);
    act(() => {
      editor.commands.deleteRange({ from: 0, to: 2 });
    });
    const before = types(editor);
    await act(async () => {
      d.resolve({ key: 'N-9', title: 'Sub' });
      await d.promise;
    });
    expect(types(editor)).toEqual(before);
    expect(types(editor)).not.toContain('childPage');
  });
});
