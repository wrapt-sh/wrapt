import type { Editor, JSONContent } from '@tiptap/core';
import { render, screen } from '@testing-library/react';
import { beforeAll, describe, expect, it } from 'vitest';
import { canonicalizeDoc, parseMarkdown } from '../markdown/index.ts';
import type { EditorPreset } from '../types.ts';
import RichTextEditorImpl from './RichTextEditorImpl.tsx';
import { editorIn, makeServices, typeText } from './test-utils.tsx';

beforeAll(() => {
  const rect = { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect });
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
});

async function mount(
  preset: EditorPreset,
  props: { value?: string; readOnly?: boolean } = {},
): Promise<Editor> {
  const { container } = render(
    <RichTextEditorImpl preset={preset} services={makeServices()} {...props} />,
  );
  await screen.findByRole('textbox');
  const editor = editorIn(container);
  if (props.readOnly !== true) editor.commands.focus('end');
  return editor;
}

const content = (editor: Editor): JSONContent[] => editor.getJSON().content;

describe('typed = parsed', () => {
  const CASES = [
    '[[T-205]] z',
    '[[t-205]] z',
    'see [[T-205|the task]] z',
    '[[N-12]]z',
    '[[c-9|Acme Co.]] and [[d-3]] z',
    '[[nope]] z',
    '[[T-205 z',
    '@maya z',
    '@maya, z',
    '@maya; z',
    '@maya: z',
    '@maya! z',
    '@maya? z',
    '(@maya) z',
    '[@maya] z',
    '{@maya} z',
    '"@maya" z',
    "'@maya' z",
    '@maya. z',
    '@maya.b z',
    '@a.b_c-d z',
    '@a-- z',
    'hi@maya z',
    '@@maya z',
    '@ z',
    '@-a z',
    '@maya_ z',
    '@Tom-Becker z',
    '@t1 and @t2 z',
  ];
  for (const preset of ['note', 'comment', 'description'] as const) {
    for (const text of CASES) {
      it(`${preset}: ${JSON.stringify(text)}`, async () => {
        const editor = await mount(preset);
        typeText(editor, text);
        expect(canonicalizeDoc(editor.getJSON())).toEqual(parseMarkdown(text));
      });
    }
  }
});

describe('entityRef rule', () => {
  it('makes a chip with a canonical ref', async () => {
    const editor = await mount('note');
    typeText(editor, 'a [[t-205]]');
    expect(content(editor)[0]?.content).toEqual([
      { type: 'text', text: 'a ' },
      { type: 'entityRef', attrs: { ref: 'T-205', label: null } },
    ]);
  });

  it('keeps the label', async () => {
    const editor = await mount('comment');
    typeText(editor, '[[T-205|the task]]');
    expect(content(editor)[0]?.content?.[0]?.attrs).toEqual({ ref: 'T-205', label: 'the task' });
  });

  it('does not exist in draft', async () => {
    const editor = await mount('draft');
    typeText(editor, '[[T-205]]');
    expect(content(editor)[0]?.content).toEqual([{ type: 'text', text: '[[T-205]]' }]);
  });

  it('undo restores the typed text', async () => {
    const editor = await mount('note');
    typeText(editor, '[[T-205]]');
    expect(content(editor)[0]?.content?.[0]?.type).toBe('entityRef');
    editor.commands.undo();
    expect(content(editor)[0]?.content).toEqual([{ type: 'text', text: '[[T-205]]' }]);
  });
});

describe('mention rule', () => {
  it('converts at a terminator and keeps it', async () => {
    const editor = await mount('draft');
    typeText(editor, 'hi @maya ');
    expect(content(editor)[0]?.content).toEqual([
      { type: 'text', text: 'hi ' },
      { type: 'mention', attrs: { handle: 'maya', user_id: null } },
      { type: 'text', text: ' ' },
    ]);
  });

  it('converts the longest mention before the terminator', async () => {
    const editor = await mount('comment');
    typeText(editor, '@maya. ');
    expect(content(editor)[0]?.content).toEqual([
      { type: 'mention', attrs: { handle: 'maya', user_id: null } },
      { type: 'text', text: '. ' },
    ]);
  });

  it('never converts while the handle may continue', async () => {
    const editor = await mount('note');
    for (const char of '@a.b_c-d') {
      typeText(editor, char);
      expect(content(editor)[0]?.content?.every((n) => n.type === 'text')).toBe(true);
    }
    typeText(editor, ',');
    expect(content(editor)[0]?.content?.[0]).toEqual({
      type: 'mention',
      attrs: { handle: 'a.b_c-d', user_id: null },
    });
  });

  it('leaves e-mail addresses alone', async () => {
    const editor = await mount('note');
    typeText(editor, 'maya@x.example ');
    expect(content(editor)[0]?.content).toEqual([{ type: 'text', text: 'maya@x.example ' }]);
  });

  it('undo restores the typed text', async () => {
    const editor = await mount('note');
    typeText(editor, '@maya ');
    editor.commands.undo();
    expect(content(editor)[0]?.content).toEqual([{ type: 'text', text: '@maya ' }]);
  });

  it('does not run in code spans or code blocks', async () => {
    const editor = await mount('note', { value: '```\n\n```\n\nx `y` z' });
    editor.commands.focus(3);
    typeText(editor, '@maya [[T-1]] ');
    expect(JSON.stringify(content(editor)[0])).not.toContain('mention');
    expect(JSON.stringify(content(editor)[0])).not.toContain('entityRef');
    editor.commands.setContent({
      type: 'doc',
      content: [
        { type: 'paragraph', content: [{ type: 'text', text: 'c', marks: [{ type: 'code' }] }] },
      ],
    });
    editor.commands.focus('end');
    typeText(editor, '@maya ');
    expect(JSON.stringify(content(editor)[0])).not.toContain('mention');
  });

  it('never converts in a read-only editor', async () => {
    const editor = await mount('note', { readOnly: true });
    typeText(editor, '@maya [[T-1]] ');
    expect(content(editor)[0]?.content).toEqual([{ type: 'text', text: '@maya [[T-1]] ' }]);
  });
});
