import type { Editor } from '@tiptap/core';
import { act, render, screen, within } from '@testing-library/react';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { isInsideEditorSurface } from '../surface.ts';
import type { RichTextEditorProps } from '../types.ts';
import type { SlashStore } from './note-ui/slash-menu.ts';
import RichTextEditorImpl from './RichTextEditorImpl.tsx';
import { blocksOf, editorIn, makeServices, press, toolbarNames, typeText } from './test-utils.tsx';

beforeAll(() => {
  const rect = { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect });
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
});

const ESCAPE = { key: 'Escape', keyCode: 27 };

async function mount(props: Partial<RichTextEditorProps> = {}) {
  const view = render(
    <RichTextEditorImpl
      preset="description"
      chrome="floating"
      services={makeServices({
        uploadFile: () => Promise.resolve({ url: '/files/x.png', name: 'x.png' }),
      })}
      {...props}
    />,
  );
  await screen.findByRole('textbox');
  const editor = editorIn(view.container);
  editor.commands.focus('end');
  return { ...view, editor };
}

const storeOf = (editor: Editor): SlashStore =>
  (editor.storage as unknown as { wraptSlash: { store: SlashStore } }).wraptSlash.store;
const menu = (): HTMLElement => screen.getByRole('listbox', { name: 'Blocks' });
const labels = (): string[] =>
  within(menu())
    .getAllByRole('option')
    .map((o) => o.querySelector('.sl-label')?.textContent as string);

describe('chrome="floating" on the description preset', () => {
  it('has no permanent toolbar; the default keeps it', async () => {
    const floating = await mount();
    expect(toolbarNames(floating.container)).toEqual([]);
    expect(floating.container.querySelector('[role="group"][aria-label="Formatting"]')).toBeNull();
    floating.unmount();
    const view = render(<RichTextEditorImpl preset="description" services={makeServices()} />);
    await screen.findByRole('textbox');
    expect(toolbarNames(view.container).length).toBeGreaterThan(0);
  });

  it("'toolbar' is the same as no prop", async () => {
    const view = render(
      <RichTextEditorImpl preset="description" chrome="toolbar" services={makeServices()} />,
    );
    await screen.findByRole('textbox');
    expect(toolbarNames(view.container).length).toBeGreaterThan(0);
  });

  it('marks the wrapper as the editing surface and keeps the description preset', async () => {
    const { container } = await mount();
    const root = container.querySelector<HTMLElement>('.wrapt-editor');
    expect(root).toHaveAttribute('data-preset', 'description');
    expect(root).toHaveAttribute('data-wrapt-editor-surface');
    expect(isInsideEditorSurface(container.querySelector('.ProseMirror'))).toBe(true);
    expect(isInsideEditorSurface(document.body)).toBe(false);
  });

  it('opens the slash menu on "/" with only what the description preset allows', async () => {
    const { editor } = await mount();
    act(() => {
      typeText(editor, '/');
    });
    expect(labels()).toEqual([
      'Text',
      'Heading 2',
      'Heading 3',
      'Quote',
      'Divider',
      'Bulleted list',
      'Numbered list',
      'To-do list',
      'Code',
      'Table',
    ]);
  });

  it('never offers H1, callout, card, toggle, sub-page, image or file, even by name', async () => {
    const { editor } = await mount({
      noteActions: { createChildPage: () => Promise.resolve(null) },
    });
    for (const query of ['heading 1', 'callout', 'card', 'toggle', 'sub', 'image', 'file']) {
      act(() => {
        editor.commands.setContent('<p></p>');
        editor.commands.focus('end');
        typeText(editor, `/${query}`);
      });
      expect(screen.queryByRole('option')).toBeNull();
    }
  });

  it('the slash menu row inserts an allowed block, and a direct call for a refused kind does nothing', async () => {
    const { editor } = await mount();
    act(() => {
      typeText(editor, '/');
    });
    act(() => {
      within(menu())
        .getByRole('option', { name: /Heading 2/ })
        .click();
    });
    expect(blocksOf(editor)[0]).toMatchObject({ type: 'heading', attrs: { level: 2 } });
    act(() => {
      editor.commands.setContent('<p>/</p>');
      editor.commands.focus('end');
      storeOf(editor).run('callout');
      storeOf(editor).run('h1');
      storeOf(editor).run('toggle');
    });
    expect(blocksOf(editor).map((b) => b.type)).toEqual(['paragraph']);
  });

  it('"Turn into" lists only the allowed text blocks', async () => {
    const { editor } = await mount({ value: 'Some words' });
    editor.commands.focus('end');
    act(() => {
      storeOf(editor).openTurnInto();
    });
    expect(labels()).toEqual([
      'Text',
      'Heading 2',
      'Heading 3',
      'Quote',
      'Bulleted list',
      'Numbered list',
      'To-do list',
      'Code',
    ]);
  });

  it('keeps the Markdown input rules (## makes a level-2 heading, - a list), and # stays text', async () => {
    const { editor } = await mount();
    act(() => {
      typeText(editor, '## ');
    });
    expect(blocksOf(editor)[0]).toMatchObject({ type: 'heading', attrs: { level: 2 } });
    act(() => {
      editor.commands.setContent('<p></p>');
      editor.commands.focus('end');
      typeText(editor, '- ');
    });
    expect(blocksOf(editor)[0]?.type).toBe('bulletList');
    act(() => {
      editor.commands.setContent('<p></p>');
      editor.commands.focus('end');
      typeText(editor, '# ');
    });
    expect(blocksOf(editor)[0]?.type).toBe('paragraph');
  });

  it('marks the slash menu portal as part of the editing surface', async () => {
    const { editor } = await mount();
    act(() => {
      typeText(editor, '/');
    });
    const option = within(menu()).getAllByRole('option')[0] as HTMLElement;
    expect(isInsideEditorSurface(option)).toBe(true);
  });

  it('Escape closes the slash menu first, then calls onEscape', async () => {
    const onEscape = vi.fn();
    const { editor } = await mount({ onEscape });
    act(() => {
      typeText(editor, '/');
    });
    expect(menu()).toBeInTheDocument();
    act(() => {
      expect(press(editor, ESCAPE)).toBe(true);
    });
    expect(screen.queryByRole('listbox', { name: 'Blocks' })).toBeNull();
    expect(onEscape).not.toHaveBeenCalled();
    act(() => {
      press(editor, ESCAPE);
    });
    expect(onEscape).toHaveBeenCalledOnce();
  });

  it('does not add the block gutter, the upload status or the note placeholder', async () => {
    const { container } = await mount();
    expect(container.querySelector('.blk-gutter')).toBeNull();
    expect(document.querySelector('.blk-gutter')).toBeNull();
    expect(screen.queryByLabelText('Choose files to insert')).toBeNull();
  });

  it('ignores chrome on the note preset', async () => {
    const view = render(
      <RichTextEditorImpl preset="note" chrome="floating" services={makeServices()} />,
    );
    await screen.findByRole('textbox');
    expect(view.container.querySelector('[data-chrome]')).toBeNull();
  });
});
