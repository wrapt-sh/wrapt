import type { Editor } from '@tiptap/core';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { useState } from 'react';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { serializeMarkdown } from '../markdown/index.ts';
import type { RichTextEditorProps } from '../types.ts';
import RichTextEditorImpl from './RichTextEditorImpl.tsx';
import { editorIn, KEYS, makeServices, press, typeText } from './test-utils.tsx';

beforeAll(() => {
  const rect = { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect });
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
});

afterEach(() => {
  vi.useRealTimers();
});

async function mount(props: Partial<RichTextEditorProps> = {}) {
  const onSubmit = vi.fn<(markdown: string) => void>();
  const onChange = vi.fn<(markdown: string) => void>();
  const services = makeServices();
  const result = render(
    <RichTextEditorImpl
      preset="comment"
      services={services}
      onSubmit={onSubmit}
      onChange={onChange}
      {...props}
    />,
  );
  await waitFor(() => {
    expect(result.container.querySelector('.ProseMirror')).not.toBeNull();
  });
  const editor = editorIn(result.container);
  const box = editor.view.dom;
  if (props.autoFocus === true) {
    await waitFor(() => {
      expect(editor.state.selection.from).toBe(editor.state.doc.content.size - 1);
      expect(box).toHaveFocus();
    });
  } else if (props.readOnly !== true) {
    editor.commands.focus('end');
  }
  vi.useFakeTimers();
  return { ...result, box, editor, services, onSubmit, onChange };
}

const mention = { type: 'mention', attrs: { handle: 'maya', user_id: null } };
const inline = (editor: Editor) => editor.getJSON().content[0]?.content;

describe('pending typed mentions', () => {
  it('finalises before Mod-Enter submits and flushes onChange', async () => {
    const { editor, onSubmit, onChange } = await mount();
    act(() => {
      typeText(editor, 'Thanks @maya');
      expect(press(editor, KEYS.submit)).toBe(true);
    });
    expect(onSubmit).toHaveBeenCalledExactlyOnceWith('Thanks @maya\n');
    expect(onChange).toHaveBeenCalledExactlyOnceWith('Thanks @maya\n');
    expect(inline(editor)).toEqual([{ type: 'text', text: 'Thanks ' }, mention]);
  });

  it('finalises on blur before flushing onChange', async () => {
    const { box, editor, onChange } = await mount();
    act(() => {
      typeText(editor, 'Thanks @maya');
      fireEvent.blur(box);
    });
    expect(onChange).toHaveBeenCalledExactlyOnceWith('Thanks @maya\n');
    expect(inline(editor)).toEqual([{ type: 'text', text: 'Thanks ' }, mention]);
  });

  it('finalises on Enter before creating a new paragraph', async () => {
    const { editor, onSubmit } = await mount();
    act(() => {
      typeText(editor, '@maya');
      expect(press(editor, KEYS.enter)).toBe(true);
    });
    expect(editor.getJSON().content).toMatchObject([
      { type: 'paragraph', content: [mention] },
      { type: 'paragraph' },
    ]);
    expect(editor.state.selection.$from.parent.textContent).toBe('');
    expect(onSubmit).not.toHaveBeenCalled();
  });

  it('uses the mention grammar with a virtual terminator and keeps a trailing period', async () => {
    const { editor, onSubmit } = await mount();
    act(() => {
      typeText(editor, '@maya.');
      press(editor, KEYS.submit);
    });
    expect(inline(editor)).toEqual([mention, { type: 'text', text: '.' }]);
    expect(onSubmit).toHaveBeenCalledExactlyOnceWith('@maya.\n');
  });

  it('finalises pasted text on Mod-Enter', async () => {
    const { editor, onSubmit } = await mount();
    act(() => {
      editor.view.pasteText('hi @maya');
      press(editor, KEYS.submit);
    });
    expect(inline(editor)).toEqual([{ type: 'text', text: 'hi ' }, mention]);
    expect(onSubmit).toHaveBeenCalledExactlyOnceWith('hi @maya\n');
  });

  for (const preset of ['description', 'draft', 'note'] as const) {
    it(`finalises in the ${preset} preset`, async () => {
      const { editor, onSubmit } = await mount({ preset });
      act(() => {
        typeText(editor, '@maya');
        press(editor, KEYS.submit);
      });
      expect(inline(editor)).toEqual([mention]);
      expect(onSubmit).toHaveBeenCalledExactlyOnceWith('@maya\n');
    });
  }

  it('maps input ranges through edits before the mention', async () => {
    const { editor, onSubmit } = await mount();
    act(() => {
      typeText(editor, 'Thanks @maya');
      editor.commands.insertContentAt(1, 'Well, ');
      editor.commands.deleteRange({ from: 1, to: 3 });
      editor.commands.setTextSelection('ll, Thanks @maya'.length + 1);
      press(editor, KEYS.submit);
    });
    expect(inline(editor)).toEqual([{ type: 'text', text: 'll, Thanks ' }, mention]);
    expect(onSubmit).toHaveBeenCalledExactlyOnceWith('ll, Thanks @maya\n');
  });

  it('keeps tracked input when the host echoes onChange as value', async () => {
    const onSubmit = vi.fn<(markdown: string) => void>();
    function Controlled() {
      const [value, setValue] = useState('');
      return (
        <RichTextEditorImpl
          preset="comment"
          services={makeServices()}
          value={value}
          onChange={setValue}
          onSubmit={onSubmit}
        />
      );
    }
    const { container } = render(<Controlled />);
    await screen.findByRole('textbox');
    const editor = editorIn(container);
    editor.commands.focus('end');
    vi.useFakeTimers();
    await act(async () => {
      typeText(editor, '@maya');
      await vi.advanceTimersByTimeAsync(150);
    });
    act(() => {
      press(editor, KEYS.submit);
    });
    expect(inline(editor)).toEqual([mention]);
    expect(onSubmit).toHaveBeenCalledExactlyOnceWith('@maya\n');
  });

  it('clears tracked input when an external value replaces the document', async () => {
    const { editor, services, onSubmit, onChange, rerender, box } = await mount();
    act(() => {
      typeText(editor, 'Hello @maya');
    });
    const value = 'Other \\@maya\n';
    rerender(
      <RichTextEditorImpl
        preset="comment"
        services={services}
        value={value}
        onSubmit={onSubmit}
        onChange={onChange}
      />,
    );
    act(() => {
      editor.commands.setTextSelection('Other @maya'.length + 1);
      fireEvent.blur(box);
      press(editor, KEYS.submit);
    });
    expect(inline(editor)).toEqual([{ type: 'text', text: 'Other @maya' }]);
    expect(onChange).not.toHaveBeenCalled();
    expect(onSubmit).toHaveBeenCalledExactlyOnceWith(value);
    expect(serializeMarkdown(editor.getJSON())).toBe(value);
  });

  for (const autoFocus of [false, true]) {
    it(`preserves a loaded escaped mention on blur and submit with the caret ${autoFocus ? 'autofocused at its end' : 'elsewhere'}`, async () => {
      const value = 'Hello \\@maya\n';
      const { box, editor, onSubmit, onChange } = await mount({ value, autoFocus });
      act(() => {
        if (!autoFocus) editor.commands.setTextSelection(1);
        fireEvent.blur(box);
        press(editor, KEYS.submit);
      });
      expect(inline(editor)).toEqual([{ type: 'text', text: 'Hello @maya' }]);
      expect(serializeMarkdown(editor.getJSON())).toBe(value);
      expect(onChange).not.toHaveBeenCalled();
      expect(onSubmit).toHaveBeenCalledExactlyOnceWith(value);
    });
  }

  it('does not finalise a loaded handle when only its suffix was typed', async () => {
    const { editor, onSubmit } = await mount({ value: 'Hello \\@ma\n' });
    act(() => {
      typeText(editor, 'ya');
      press(editor, KEYS.submit);
    });
    expect(inline(editor)).toEqual([{ type: 'text', text: 'Hello @maya' }]);
    expect(onSubmit).toHaveBeenCalledExactlyOnceWith('Hello \\@maya\n');
  });

  it('does not treat a programmatic insertion as user input', async () => {
    const { editor, onSubmit } = await mount();
    act(() => {
      editor.commands.insertContent('@maya');
      press(editor, KEYS.submit);
    });
    expect(inline(editor)).toEqual([{ type: 'text', text: '@maya' }]);
    expect(onSubmit).toHaveBeenCalledExactlyOnceWith('\\@maya\n');
  });

  it('does not expand tracked input to include a programmatic insertion inside a handle', async () => {
    const { editor, onSubmit } = await mount();
    act(() => {
      typeText(editor, '@mya');
      editor.commands.insertContentAt(3, 'a');
      editor.commands.setTextSelection(6);
      press(editor, KEYS.submit);
    });
    expect(inline(editor)).toEqual([{ type: 'text', text: '@maya' }]);
    expect(onSubmit).toHaveBeenCalledExactlyOnceWith('\\@maya\n');
  });

  it('only finalises the mention at the caret', async () => {
    const { editor, onSubmit } = await mount();
    act(() => {
      editor.view.pasteText('@maya and @tom');
      press(editor, KEYS.submit);
    });
    expect(inline(editor)).toEqual([
      { type: 'text', text: '@maya and ' },
      { type: 'mention', attrs: { handle: 'tom', user_id: null } },
    ]);
    expect(onSubmit).toHaveBeenCalledExactlyOnceWith('\\@maya and @tom\n');
  });

  for (const text of ['hi@maya', '@@maya', '@-maya', '@maya@x']) {
    it(`keeps ${JSON.stringify(text)} as text according to the mention grammar`, async () => {
      const { editor } = await mount();
      act(() => {
        typeText(editor, text);
        press(editor, KEYS.submit);
      });
      expect(inline(editor)).toEqual([{ type: 'text', text }]);
    });
  }

  for (const kind of ['span', 'block'] as const) {
    it(`keeps a typed @maya in a code ${kind} on blur, submit and Enter`, async () => {
      const { box, editor, onSubmit } = await mount();
      act(() => {
        if (kind === 'span') editor.commands.setCode();
        else editor.commands.setCodeBlock();
        typeText(editor, '@maya');
        fireEvent.blur(box);
        press(editor, KEYS.submit);
      });
      expect(onSubmit).toHaveBeenCalledExactlyOnceWith(
        kind === 'span' ? '`@maya`\n' : '```\n@maya\n```\n',
      );
      expect(editor.getJSON().content[0]).toMatchObject(
        kind === 'span'
          ? { content: [{ type: 'text', text: '@maya', marks: [{ type: 'code' }] }] }
          : { type: 'codeBlock', content: [{ type: 'text', text: '@maya' }] },
      );
      act(() => {
        press(editor, KEYS.enter);
      });
      expect(JSON.stringify(editor.getJSON())).not.toContain('"mention"');
    });
  }

  it('does not finalise a handle that crosses the end of a code span', async () => {
    const { editor } = await mount();
    act(() => {
      editor.commands.setCode();
      typeText(editor, '@ma');
      editor.commands.unsetCode();
      typeText(editor, 'ya');
      press(editor, KEYS.submit);
    });
    expect(inline(editor)).toEqual([
      { type: 'text', text: '@ma', marks: [{ type: 'code' }] },
      { type: 'text', text: 'ya' },
    ]);
  });

  it('does not finalise with a nonempty selection', async () => {
    const { box, editor } = await mount();
    act(() => {
      typeText(editor, '@maya');
      editor.commands.setTextSelection({ from: 1, to: 6 });
      fireEvent.blur(box);
      press(editor, KEYS.submit);
    });
    expect(inline(editor)).toEqual([{ type: 'text', text: '@maya' }]);
  });

  it('does not finalise in a read-only editor', async () => {
    const { box, editor, onSubmit } = await mount({ readOnly: true });
    act(() => {
      typeText(editor, '@maya');
      fireEvent.blur(box);
      press(editor, KEYS.submit);
    });
    expect(inline(editor)).toEqual([{ type: 'text', text: '@maya' }]);
    expect(onSubmit).not.toHaveBeenCalled();
  });
});
