import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { NodeSelection } from '@tiptap/pm/state';
import { StrictMode, Suspense, useRef, useState } from 'react';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { RichTextEditor } from '../index.ts';
import type { EditorPreset, RichTextEditorProps } from '../types.ts';
import RichTextEditorImpl from './RichTextEditorImpl.tsx';
import {
  blocksOf,
  editorIn,
  KEYS,
  makeServices,
  press,
  toolbarNames,
  typeText,
} from './test-utils.tsx';

// jsdom has no layout; ProseMirror asks ranges for rectangles when it scrolls to a selection.
beforeAll(() => {
  const rect = { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect });
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
});

afterEach(() => {
  vi.useRealTimers();
});

const UUID = '0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b';

async function mount(props: Partial<RichTextEditorProps> & { preset?: EditorPreset } = {}) {
  const result = render(<RichTextEditorImpl preset="note" services={makeServices()} {...props} />);
  const box = await screen.findByRole('textbox');
  return { ...result, box, editor: editorIn(result.container) };
}

describe('loading', () => {
  it('shows a skeleton while the chunks load, then the editor', async () => {
    const { container } = render(
      <RichTextEditorImpl preset="description" services={makeServices()} />,
    );
    expect(container.querySelector('[aria-busy="true"]')).not.toBeNull();
    await screen.findByRole('textbox');
    expect(container.querySelector('[aria-busy="true"]')).toBeNull();
  });

  it('the light entry is lazy: Suspense fallback, then the editor', async () => {
    render(
      <Suspense fallback={<p>fallback</p>}>
        <RichTextEditor preset="comment" services={makeServices()} />
      </Suspense>,
    );
    await screen.findByRole('textbox');
    expect(screen.queryByText('fallback')).toBeNull();
  });

  it('survives StrictMode double effects', async () => {
    render(
      <StrictMode>
        <RichTextEditorImpl preset="note" value="hello" services={makeServices()} />
      </StrictMode>,
    );
    const box = await screen.findByRole('textbox');
    expect(box).toHaveTextContent('hello');
    expect(document.querySelectorAll('.ProseMirror')).toHaveLength(1);
  });
});

describe('presets restrict creation, not content (D2)', () => {
  const actions: Record<EditorPreset, string[]> = {
    comment: [
      'Bold',
      'Italic',
      'Strikethrough',
      'Code',
      'Bulleted list',
      'Numbered list',
      'Code block',
      'Undo',
      'Redo',
    ],
    description: [
      'Bold',
      'Italic',
      'Underline',
      'Strikethrough',
      'Highlight',
      'Code',
      'Heading 2',
      'Heading 3',
      'Bulleted list',
      'Numbered list',
      'Task list',
      'Quote',
      'Code block',
      'Insert table',
      'Undo',
      'Redo',
    ],
    draft: [],
    // UI5 D1: the note preset has the slash menu and the selection toolbar, not the dock.
    note: [],
  };
  for (const preset of Object.keys(actions) as EditorPreset[]) {
    it(`${preset}: toolbar shows only its actions`, async () => {
      const { container } = await mount({ preset });
      expect(toolbarNames(container)).toEqual(actions[preset]);
    });
  }

  it('`# ` makes a heading in note but not in comment', async () => {
    const note = await mount({ preset: 'note' });
    typeText(note.editor, '# ');
    expect(blocksOf(note.editor)[0]?.type).toBe('heading');
    note.unmount();
    const comment = await mount({ preset: 'comment' });
    typeText(comment.editor, '# ');
    expect(blocksOf(comment.editor)[0]?.type).toBe('paragraph');
    expect(comment.box).toHaveTextContent('#');
  });

  it('description creates levels 2 and 3 only', async () => {
    const { editor } = await mount({ preset: 'description' });
    typeText(editor, '# ');
    expect(blocksOf(editor)[0]?.type).toBe('paragraph');
    editor.commands.clearContent();
    typeText(editor, '## ');
    expect(blocksOf(editor)[0]).toMatchObject({ type: 'heading', attrs: { level: 2 } });
    editor.commands.clearContent();
    typeText(editor, '#### ');
    expect(blocksOf(editor)[0]?.type).toBe('paragraph');
  });

  it('markdown marks and lists follow the preset', async () => {
    const draft = await mount({ preset: 'draft' });
    typeText(draft.editor, '- ');
    typeText(draft.editor, 'a **b** ');
    expect(blocksOf(draft.editor)[0]?.type).toBe('paragraph');
    expect(draft.box.querySelector('strong')).toBeNull();
    draft.unmount();
    const comment = await mount({ preset: 'comment' });
    typeText(comment.editor, '- ');
    expect(blocksOf(comment.editor)[0]?.type).toBe('bulletList');
    comment.editor.commands.clearContent();
    typeText(comment.editor, '- [ ] ');
    expect(JSON.stringify(comment.editor.getJSON())).not.toContain('taskList');
  });

  it('"- [ ] " and "- [x] " make a task in presets that have tasks, "[ ] " too', async () => {
    const note = await mount({ preset: 'note' });
    typeText(note.editor, '- [ ] ');
    expect(blocksOf(note.editor)[0]).toMatchObject({
      type: 'taskList',
      content: [{ type: 'taskItem', attrs: { checked: false } }],
    });
    typeText(note.editor, 'write');
    expect(note.box.querySelector('li')).toHaveTextContent('write');
    expect(note.box.querySelector('li')).not.toHaveTextContent('[');
    note.editor.commands.clearContent();
    typeText(note.editor, '- [x] ');
    expect(blocksOf(note.editor)[0]).toMatchObject({
      type: 'taskList',
      content: [{ type: 'taskItem', attrs: { checked: true } }],
    });
    note.editor.commands.clearContent();
    typeText(note.editor, '[ ] ');
    expect(blocksOf(note.editor)[0]?.type).toBe('taskList');
    note.unmount();
    const description = await mount({ preset: 'description' });
    typeText(description.editor, '- [ ] ');
    expect(blocksOf(description.editor)[0]?.type).toBe('taskList');
  });

  it('keyboard shortcuts: Mod-b bolds in comment and is swallowed in draft', async () => {
    const comment = await mount({ preset: 'comment', value: 'word' });
    comment.editor.commands.selectAll();
    expect(press(comment.editor, KEYS.bold)).toBe(true);
    expect(comment.box.querySelector('strong')).not.toBeNull();
    comment.unmount();
    const draft = await mount({ preset: 'draft', value: 'word' });
    draft.editor.commands.selectAll();
    expect(press(draft.editor, KEYS.bold)).toBe(true);
    expect(draft.box.querySelector('strong')).toBeNull();
  });

  it('content outside the preset still loads and round-trips', async () => {
    const onChange = vi.fn();
    const md = '# Title\n\n| a | b |\n| - | - |\n| 1 | 2 |\n';
    const { box, editor } = await mount({ preset: 'comment', value: md, onChange });
    expect(box.querySelector('h1')).toHaveTextContent('Title');
    expect(box.querySelector('table')).not.toBeNull();
    editor.commands.focus('end');
    typeText(editor, 'x');
    act(() => {
      fireEvent.blur(box);
    });
    const last = onChange.mock.calls.at(-1)?.[0] as string;
    expect(last).toContain('# Title');
    expect(last).toContain('| a | b |');
  });

  it('toolbar buttons toggle marks and report aria-pressed', async () => {
    const { container, editor } = await mount({ preset: 'comment', value: 'word' });
    editor.commands.selectAll();
    const bold = screen.getByRole('button', { name: 'Bold' });
    expect(bold).toHaveAttribute('aria-pressed', 'false');
    fireEvent.click(bold);
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Bold' })).toHaveAttribute('aria-pressed', 'true');
    });
    expect(container.querySelector('strong')).not.toBeNull();
  });

  it('the table action inserts a table in description and note', async () => {
    const { container } = await mount({ preset: 'description' });
    fireEvent.click(screen.getByRole('button', { name: 'Insert table' }));
    await waitFor(() => {
      expect(container.querySelector('table')).not.toBeNull();
    });
  });
});

describe('value and onChange', () => {
  it('loads the value', async () => {
    const { box } = await mount({ preset: 'note', value: '## Plan\n\n- one\n- two\n' });
    expect(box.querySelector('h2')).toHaveTextContent('Plan');
    expect(box.querySelectorAll('li')).toHaveLength(2);
  });

  it('an external value change replaces the content without onChange', async () => {
    const onChange = vi.fn();
    const { rerender, box } = await mount({ preset: 'note', value: 'first', onChange });
    rerender(
      <RichTextEditorImpl
        preset="note"
        value="second"
        onChange={onChange}
        services={makeServices()}
      />,
    );
    await waitFor(() => {
      expect(box).toHaveTextContent('second');
    });
    await new Promise((r) => setTimeout(r, 250));
    expect(onChange).not.toHaveBeenCalled();
  });

  it('a value equal to what the editor emitted does not reset the content', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    const seen: string[] = [];
    function Controlled() {
      const [value, setValue] = useState('start');
      return (
        <RichTextEditorImpl
          preset="note"
          value={value}
          onChange={(md) => {
            seen.push(md);
            setValue(md);
          }}
          services={makeServices()}
        />
      );
    }
    vi.useRealTimers();
    const { container } = render(<Controlled />);
    await screen.findByRole('textbox');
    const editor = editorIn(container);
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    editor.commands.focus('end');
    typeText(editor, ' more');
    const before = editor.state.doc;
    act(() => {
      vi.advanceTimersByTime(150);
    });
    expect(seen).toEqual(['start more\n']);
    expect(editor.state.doc).toBe(before);
  });

  it('onChange fires once with canonical Markdown 150 ms after typing', async () => {
    const onChange = vi.fn();
    const { editor } = await mount({ preset: 'note', onChange });
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    editor.commands.focus();
    typeText(editor, 'hello');
    act(() => {
      vi.advanceTimersByTime(149);
    });
    expect(onChange).not.toHaveBeenCalled();
    act(() => {
      vi.advanceTimersByTime(1);
    });
    expect(onChange).toHaveBeenCalledTimes(1);
    expect(onChange).toHaveBeenCalledWith('hello\n');
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    expect(onChange).toHaveBeenCalledTimes(1);
  });

  it('flushes the pending change on blur and on unmount', async () => {
    const onChange = vi.fn();
    const { editor, box, unmount } = await mount({ preset: 'note', onChange });
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    editor.commands.focus();
    typeText(editor, 'a');
    act(() => {
      fireEvent.blur(box);
    });
    expect(onChange).toHaveBeenLastCalledWith('a\n');
    typeText(editor, 'b');
    expect(onChange).toHaveBeenCalledTimes(1);
    unmount();
    expect(onChange).toHaveBeenCalledTimes(2);
    expect(onChange).toHaveBeenLastCalledWith('ab\n');
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    expect(onChange).toHaveBeenCalledTimes(2);
  });
});

describe('onSubmit', () => {
  it('Mod-Enter calls onSubmit with the current canonical Markdown', async () => {
    const onSubmit = vi.fn();
    const { editor } = await mount({ preset: 'comment', value: 'hi', onSubmit });
    editor.commands.focus('end');
    typeText(editor, '!');
    expect(press(editor, KEYS.submit)).toBe(true);
    expect(onSubmit).toHaveBeenCalledWith('hi!\n');
  });

  it('a parent that submits what onChange gave it gets the latest typing, before the timer', async () => {
    const submitted: string[] = [];
    function Parent() {
      const latest = useRef('');
      return (
        <RichTextEditorImpl
          preset="comment"
          onChange={(md) => {
            latest.current = md;
          }}
          onSubmit={() => {
            submitted.push(latest.current);
          }}
          services={makeServices()}
        />
      );
    }
    const { container } = render(<Parent />);
    await screen.findByRole('textbox');
    const editor = editorIn(container);
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    editor.commands.focus();
    typeText(editor, 'typed just now');
    press(editor, KEYS.submit);
    expect(submitted).toEqual(['typed just now\n']);
  });

  it('without onSubmit Mod-Enter is a hard break', async () => {
    const { editor } = await mount({ preset: 'comment', value: 'a' });
    editor.commands.focus('end');
    press(editor, KEYS.submit);
    expect(JSON.stringify(editor.getJSON())).toContain('hardBreak');
  });
});

describe('accessibility', () => {
  it('is a labelled multiline textbox', async () => {
    const { box } = await mount({ preset: 'comment', ariaLabel: 'Reply' });
    expect(box).toHaveAttribute('aria-multiline', 'true');
    expect(box).toHaveAccessibleName('Reply');
    expect(box).toHaveAttribute('aria-readonly', 'false');
  });

  it('the accessible name falls back to the placeholder, then the preset name', async () => {
    const a = await mount({ preset: 'comment', placeholder: 'Write a reply' });
    expect(a.box).toHaveAccessibleName('Write a reply');
    a.unmount();
    const b = await mount({ preset: 'description' });
    expect(b.box).toHaveAccessibleName('Description');
    b.unmount();
    for (const [preset, name] of [
      ['comment', 'Comment'],
      ['draft', 'Message'],
      ['note', 'Note'],
    ] as const) {
      const c = await mount({ preset });
      expect(c.box).toHaveAccessibleName(name);
      c.unmount();
    }
  });

  it('readOnly hides the toolbar, sets aria-readonly and is not editable', async () => {
    const { box, container, editor } = await mount({ preset: 'note', readOnly: true, value: 'x' });
    expect(toolbarNames(container)).toEqual([]);
    expect(container.querySelector('[role="group"]')).toBeNull();
    expect(box).toHaveAttribute('aria-readonly', 'true');
    expect(editor.isEditable).toBe(false);
  });

  it('readOnly can change while mounted', async () => {
    const services = makeServices();
    const { rerender, box, editor } = await mount({ preset: 'note', services });
    rerender(<RichTextEditorImpl preset="note" readOnly services={services} />);
    await waitFor(() => {
      expect(box).toHaveAttribute('aria-readonly', 'true');
    });
    expect(editor.isEditable).toBe(false);
    rerender(<RichTextEditorImpl preset="note" services={services} />);
    await waitFor(() => {
      expect(box).toHaveAttribute('aria-readonly', 'false');
    });
    expect(editor.isEditable).toBe(true);
  });

  it('shows the placeholder text', async () => {
    const { box } = await mount({ preset: 'comment', placeholder: 'Say something' });
    expect(box.querySelector('p')).toHaveAttribute('data-placeholder', 'Say something');
  });
});

describe('draft counter', () => {
  it('reads "n / max", then "Over by n", announcing politely only when crossing', async () => {
    const { container, editor } = await mount({ preset: 'draft', maxLength: 10, value: 'hello' });
    const counter = container.querySelector('.wrapt-counter') as HTMLElement;
    expect(counter).toHaveTextContent('5 / 10');
    const live = container.querySelector('[role="status"]') as HTMLElement;
    expect(live).toHaveAttribute('aria-live', 'polite');
    expect(live.textContent).toBe('');
    editor.commands.focus('end');
    typeText(editor, 'abcde');
    await waitFor(() => {
      expect(counter).toHaveTextContent('10 / 10');
    });
    expect(live.textContent).toBe('');
    expect(counter).not.toHaveAttribute('data-over');
    typeText(editor, '12');
    await waitFor(() => {
      expect(counter).toHaveTextContent('Over by 2');
    });
    expect(counter).toHaveAttribute('data-over', 'true');
    expect(live).toHaveTextContent('Over by 2');
    typeText(editor, '3');
    await waitFor(() => {
      expect(counter).toHaveTextContent('Over by 3');
    });
    expect(live).toHaveTextContent('Over by 2');
    editor.commands.deleteRange({ from: 1, to: 6 });
    await waitFor(() => {
      expect(counter).toHaveTextContent('/ 10');
    });
    expect(counter).not.toHaveAttribute('data-over');
    expect(live.textContent).toBe('');
  });

  it('has no counter without maxLength', async () => {
    const { container } = await mount({ preset: 'draft' });
    expect(container.querySelector('.wrapt-counter')).toBeNull();
  });
});

describe('node views', () => {
  // The shell's chip is itself a link (ADR-0027): the wrapper must not be interactive too.
  const linkChip = (ref: string) => (
    <a data-testid="chip" href={`/r/${ref}`}>
      {ref}
    </a>
  );

  it('entityRef renders services.renderChip and opens peek or page', async () => {
    const openRef = vi.fn();
    const renderChip = vi.fn(linkChip);
    const { box } = await mount({
      preset: 'comment',
      value: 'see [[T-205]] now',
      services: makeServices({ openRef, renderChip }),
    });
    const chip = await screen.findByTestId('chip');
    expect(chip).toHaveTextContent('T-205');
    expect(renderChip).toHaveBeenCalledWith('T-205');
    expect(box).toHaveTextContent('see');
    // A click (or Enter on the focused link) opens the peek and never navigates the host link.
    expect(fireEvent.click(chip)).toBe(false);
    expect(openRef).toHaveBeenLastCalledWith('T-205', 'peek');
    expect(fireEvent.click(chip, { ctrlKey: true })).toBe(false);
    expect(openRef).toHaveBeenLastCalledWith('T-205', 'page');
    expect(fireEvent.click(chip, { metaKey: true })).toBe(false);
    expect(openRef).toHaveBeenLastCalledWith('T-205', 'page');
    expect(openRef).toHaveBeenCalledTimes(3);
  });

  it('chip wrappers are not interactive: no role, no tab stop, one link per chip', async () => {
    const { container } = await mount({
      preset: 'note',
      value: 'see [[T-205]]\n\n```harness-subpage\nN-12\n```\n',
      services: makeServices({ renderChip: linkChip }),
    });
    await screen.findAllByTestId('chip');
    for (const selector of ['.wrapt-ref', '.wrapt-ref__chip', '.wrapt-child-page__body']) {
      const el = container.querySelector(selector) as HTMLElement;
      expect(el).not.toBeNull();
      expect(el).not.toHaveAttribute('role');
      expect(el).not.toHaveAttribute('tabindex');
    }
    expect(container.querySelectorAll('[role="button"]:has(a)')).toHaveLength(0);
  });

  it('handleClickOn opens a chip node: click peek, Mod-click page', async () => {
    const openRef = vi.fn();
    const { editor } = await mount({
      preset: 'note',
      value: 'see [[T-205]]\n\n```harness-subpage\nN-12\n```\n',
      services: makeServices({ openRef, renderChip: linkChip }),
    });
    const { view } = editor;
    const find = (name: string) => {
      let found: { node: import('@tiptap/pm/model').Node; pos: number } | undefined;
      view.state.doc.descendants((node, pos) => {
        if (node.type.name === name) found = { node, pos };
      });
      return found as NonNullable<typeof found>;
    };
    const click = (name: string, init: MouseEventInit) => {
      const { node, pos } = find(name);
      const event = new MouseEvent('mouseup', { bubbles: true, cancelable: true, ...init });
      return view.someProp('handleClickOn', (f) => f(view, pos, node, pos, event, true));
    };
    expect(click('entityRef', {})).toBe(true);
    expect(openRef).toHaveBeenLastCalledWith('T-205', 'peek');
    expect(click('entityRef', { metaKey: true })).toBe(true);
    expect(openRef).toHaveBeenLastCalledWith('T-205', 'page');
    expect(click('childPage', {})).toBe(true);
    expect(openRef).toHaveBeenLastCalledWith('N-12', 'peek');
    expect(click('childPage', { ctrlKey: true })).toBe(true);
    expect(openRef).toHaveBeenLastCalledWith('N-12', 'page');
    expect(openRef).toHaveBeenCalledTimes(4);
    // other nodes are left to ProseMirror
    const paragraph = view.state.doc.child(0);
    const other = new MouseEvent('mouseup', { bubbles: true });
    expect(
      view.someProp('handleClickOn', (f) => f(view, 1, paragraph, 0, other, true)),
    ).toBeFalsy();
  });

  it('Enter on a selected chip peeks, Mod-Enter opens the page and does not submit', async () => {
    const openRef = vi.fn();
    const onSubmit = vi.fn();
    const { editor } = await mount({
      preset: 'note',
      value: 'see [[T-205]] now',
      onSubmit,
      services: makeServices({ openRef, renderChip: linkChip }),
    });
    let chipPos = -1;
    editor.state.doc.descendants((node, pos) => {
      if (node.type.name === 'entityRef') chipPos = pos;
    });
    act(() => {
      editor.view.dispatch(
        editor.state.tr.setSelection(NodeSelection.create(editor.state.doc, chipPos)),
      );
    });
    expect(press(editor, KEYS.enter)).toBe(true);
    expect(openRef).toHaveBeenLastCalledWith('T-205', 'peek');
    expect(press(editor, KEYS.submit)).toBe(true);
    expect(openRef).toHaveBeenLastCalledWith('T-205', 'page');
    expect(onSubmit).not.toHaveBeenCalled();
    // with the caret in text, Mod-Enter still submits and opens nothing
    act(() => {
      editor.commands.setTextSelection(2);
    });
    openRef.mockClear();
    expect(press(editor, KEYS.submit)).toBe(true);
    expect(onSubmit).toHaveBeenCalledTimes(1);
    expect(openRef).not.toHaveBeenCalled();
  });

  it('entityCard uses renderEmbed, falling back to renderChip', async () => {
    const md = '```harness-embed\nT-205\n```\n';
    const withEmbed = await mount({
      preset: 'note',
      value: md,
      services: makeServices({ renderEmbed: (ref) => <div data-testid="embed">card {ref}</div> }),
    });
    expect(await screen.findByTestId('embed')).toHaveTextContent('card T-205');
    withEmbed.unmount();
    await mount({ preset: 'note', value: md });
    expect(await screen.findByTestId('chip')).toHaveTextContent('T-205');
  });

  it('childPage renders a chip for the page key with a page icon', async () => {
    const { container } = await mount({ preset: 'note', value: '```harness-subpage\nN-12\n```\n' });
    expect(await screen.findByTestId('chip')).toHaveTextContent('N-12');
    expect(container.querySelector('[data-type="child-page"] svg')).not.toBeNull();
  });

  it('childPage uses services.renderChildPage when present and still opens through chipOpening', async () => {
    const openRef = vi.fn();
    const renderChildPage = vi.fn((key: string) => <span data-testid="card">card {key}</span>);
    const { container, editor } = await mount({
      preset: 'note',
      value: '```harness-subpage\nN-12\n```\n',
      services: makeServices({ openRef, renderChildPage }),
    });
    expect(await screen.findByTestId('card')).toHaveTextContent('card N-12');
    expect(renderChildPage).toHaveBeenCalledWith('N-12');
    expect(screen.queryByTestId('chip')).toBeNull();
    // pointer click
    let pos = -1;
    editor.state.doc.descendants((node, p) => {
      if (node.type.name === 'childPage') pos = p;
    });
    const node = editor.state.doc.nodeAt(pos) as NonNullable<
      ReturnType<typeof editor.state.doc.nodeAt>
    >;
    const { view } = editor;
    const event = new MouseEvent('mouseup', { bubbles: true, cancelable: true });
    expect(view.someProp('handleClickOn', (f) => f(view, pos, node, pos, event, true))).toBe(true);
    expect(openRef).toHaveBeenLastCalledWith('N-12', 'peek');
    // keyboard: Enter on the selected card
    openRef.mockClear();
    act(() => {
      editor.view.dispatch(
        editor.state.tr.setSelection(NodeSelection.create(editor.state.doc, pos)),
      );
    });
    expect(press(editor, KEYS.enter)).toBe(true);
    expect(openRef).toHaveBeenLastCalledWith('N-12', 'peek');
    // keyboard-originated click (detail 0) on the rendered card
    openRef.mockClear();
    act(() => {
      (container.querySelector('[data-testid="card"]') as HTMLElement).dispatchEvent(
        new MouseEvent('click', { bubbles: true, cancelable: true, detail: 0 }),
      );
    });
    expect(openRef).toHaveBeenLastCalledWith('N-12', 'peek');
  });

  describe('one childPage per page key', () => {
    const child = (key: string) => ({ type: 'childPage', attrs: { note_id: key } });
    const para = (text: string) => ({ type: 'paragraph', content: [{ type: 'text', text }] });
    const keys = (editor: ReturnType<typeof editorIn>) => {
      const found: string[] = [];
      editor.state.doc.descendants((node) => {
        if (node.type.name === 'childPage') found.push(String(node.attrs['note_id']));
      });
      return found;
    };
    const order = (editor: ReturnType<typeof editorIn>) =>
      editor.state.doc.children.map((n) => n.type.name);

    it('system block first, then the client inserts the same key at the cursor: one card, at the cursor', async () => {
      const { editor } = await mount({ preset: 'note' });
      act(() => {
        editor.commands.setContent({
          type: 'doc',
          content: [para('top'), para('end'), child('N-9')],
        });
        editor.commands.setTextSelection(2);
        editor.commands.insertContent(child('N-9'));
      });
      expect(keys(editor)).toEqual(['N-9']);
      expect(order(editor).indexOf('childPage')).toBeLessThan(order(editor).length - 1);
    });

    it('client first, then an appended duplicate: one card remains', async () => {
      const { editor } = await mount({ preset: 'note' });
      act(() => {
        editor.commands.setContent({ type: 'doc', content: [para('top'), child('N-9')] });
        editor.commands.insertContentAt(editor.state.doc.content.size, child('N-9'));
      });
      expect(keys(editor)).toEqual(['N-9']);
    });

    it('different keys both stay', async () => {
      const { editor } = await mount({ preset: 'note' });
      act(() => {
        editor.commands.setContent({ type: 'doc', content: [child('N-9'), child('N-10')] });
      });
      expect(keys(editor)).toEqual(['N-9', 'N-10']);
    });

    it('a read-only editor does not modify the document', async () => {
      const { editor } = await mount({ preset: 'note', readOnly: true });
      act(() => {
        editor.commands.setContent({ type: 'doc', content: [child('N-9'), child('N-9')] });
      });
      expect(keys(editor)).toEqual(['N-9', 'N-9']);
    });
  });

  it('callout shows an icon and a hidden variant label around its content', async () => {
    const { container } = await mount({ preset: 'note', value: '> [!WARNING]\n> careful here\n' });
    const callout = container.querySelector('[data-type="callout"]') as HTMLElement;
    expect(callout).toHaveAttribute('data-variant', 'warning');
    expect(callout.querySelector('svg')).not.toBeNull();
    expect(callout.querySelector('.wrapt-sr-only')).toHaveTextContent('Warning');
    expect(callout).toHaveTextContent('careful here');
  });

  it('harnessImage loads nothing without fileUrl and shows the alt text', async () => {
    const md = `![a diagram](harness-file:${UUID})\n`;
    const { container } = await mount({ preset: 'note', value: md });
    const image = container.querySelector('[data-type="harness-image"]');
    expect(container.querySelector('img')).toBeNull();
    expect(image).toHaveTextContent('a diagram');
  });

  it('harnessImage renders an img when fileUrl gives a URL, with its caption', async () => {
    const fileUrl = vi.fn((id: string) => `https://files.example/${id}`);
    const { container, editor } = await mount({
      preset: 'note',
      services: makeServices({ fileUrl }),
    });
    editor.commands.setContent({
      type: 'doc',
      content: [
        { type: 'harnessImage', attrs: { file_id: UUID, alt: 'chart', caption: 'Figure 1' } },
      ],
    });
    await waitFor(() => {
      expect(container.querySelector('img')).not.toBeNull();
    });
    expect(fileUrl).toHaveBeenCalledWith(UUID);
    expect(container.querySelector('img')).toHaveAttribute('src', `https://files.example/${UUID}`);
    expect(container.querySelector('img')).toHaveAttribute('alt', 'chart');
    expect(container.querySelector('img')).toHaveAttribute('loading', 'lazy');
    expect(container.querySelector('img')).toHaveAttribute('decoding', 'async');
    expect(container.querySelector('figcaption')).toHaveTextContent('Figure 1');
  });

  it('harnessFile shows an icon, the name and the formatted size', async () => {
    const { container, editor } = await mount({ preset: 'note' });
    editor.commands.setContent({
      type: 'doc',
      content: [{ type: 'harnessFile', attrs: { file_id: UUID, name: 'report.pdf', size: 1536 } }],
    });
    await waitFor(() => {
      expect(container.querySelector('[data-type="harness-file"]')).not.toBeNull();
    });
    const row = container.querySelector('[data-type="harness-file"]') as HTMLElement;
    expect(row).toHaveTextContent('report.pdf');
    expect(row).toHaveTextContent('1.5 KB');
    expect(row.querySelector('svg')).not.toBeNull();
  });

  it('mention keeps the plain @handle rendering', async () => {
    const { box } = await mount({ preset: 'comment', value: 'hi @maya' });
    expect(box.querySelector('[data-type="mention"]')).toHaveTextContent('@maya');
  });
});

describe('content errors', () => {
  it('shows an alert, calls onContentError and turns read-only', async () => {
    vi.resetModules();
    vi.doMock('../markdown/index.ts', async (importOriginal) => {
      const original = await importOriginal<typeof import('../markdown/index.ts')>();
      return {
        ...original,
        parseMarkdown: (md: string) =>
          md === 'BROKEN'
            ? { type: 'doc', content: [{ type: 'bogusNode' }] }
            : original.parseMarkdown(md),
      };
    });
    const { default: Impl } = await import('./RichTextEditorImpl.tsx');
    const onContentError = vi.fn();
    const { container } = render(
      <Impl
        preset="comment"
        value="BROKEN"
        onContentError={onContentError}
        services={makeServices()}
      />,
    );
    const alert = await screen.findByRole('alert');
    expect(alert).toBeInTheDocument();
    expect(onContentError).toHaveBeenCalledTimes(1);
    expect(onContentError.mock.calls[0]?.[0]).toBeInstanceOf(Error);
    expect(screen.getByRole('textbox')).toHaveAttribute('aria-readonly', 'true');
    expect(editorIn(container).isEditable).toBe(false);
    vi.doUnmock('../markdown/index.ts');
  });
});
