import { act, render, screen } from '@testing-library/react';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import type { RichTextEditorProps } from '../types.ts';
import RichTextEditorImpl from './RichTextEditorImpl.tsx';
import { editorIn, makeServices, press, typeText } from './test-utils.tsx';

beforeAll(() => {
  const rect = { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect });
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
});

const ESCAPE = { key: 'Escape', keyCode: 27 };
const services = () =>
  makeServices({
    searchRefs: () => Promise.resolve([{ ref: 'T-1', kind: 'task', title: 'Prepare the demo' }]),
    searchPeople: () => Promise.resolve([{ user_id: 'u-maya', handle: 'maya', name: 'Maya Lind' }]),
  });

async function mount(props: Partial<RichTextEditorProps> = {}) {
  const hostServices = services();
  const view = render(<RichTextEditorImpl preset="comment" services={hostServices} {...props} />);
  await screen.findByRole('textbox');
  return { ...view, editor: editorIn(view.container), hostServices };
}

describe('onEscape', () => {
  it('calls the host once and consumes Escape when no suggestion list is open', async () => {
    const onEscape = vi.fn();
    const { editor } = await mount({ onEscape });
    act(() => {
      expect(press(editor, ESCAPE)).toBe(true);
    });
    expect(onEscape).toHaveBeenCalledOnce();
  });

  it.each([
    ['[[ta', 'Matching items'],
    ['@ma', 'People'],
  ])('closes the %s list before allowing the host to cancel', async (query, name) => {
    const onEscape = vi.fn();
    const { editor } = await mount({ onEscape });
    act(() => {
      typeText(editor, query);
    });
    await screen.findByRole('option');
    expect(screen.getByRole('listbox', { name })).toBeInTheDocument();
    act(() => {
      expect(press(editor, ESCAPE)).toBe(true);
    });
    expect(screen.queryByRole('listbox')).toBeNull();
    expect(editor.getText()).toBe(query);
    expect(onEscape).not.toHaveBeenCalled();
    act(() => {
      expect(press(editor, ESCAPE)).toBe(true);
    });
    expect(onEscape).toHaveBeenCalledOnce();
  });

  it('without onEscape leaves keymaps unhandled and the view’s existing Escape behaviour intact', async () => {
    const { editor } = await mount({ value: 'A draft' });
    const event = new KeyboardEvent('keydown', { ...ESCAPE, bubbles: true, cancelable: true });
    expect(
      editor.view.someProp('handleKeyDown', (handle) => handle(editor.view, event)),
    ).toBeFalsy();
    expect(event.defaultPrevented).toBe(false);
    // ProseMirror's captureKeyDown still consumes the native event, as before this prop existed.
    expect(press(editor, ESCAPE)).toBe(true);
    expect(editor.getText()).toBe('A draft');
  });

  it('uses the latest callback and stops consuming the keymap when the callback is removed', async () => {
    const first = vi.fn();
    const second = vi.fn();
    const { editor, rerender, hostServices } = await mount({ onEscape: first });
    rerender(<RichTextEditorImpl preset="comment" services={hostServices} onEscape={second} />);
    act(() => {
      press(editor, ESCAPE);
    });
    expect(first).not.toHaveBeenCalled();
    expect(second).toHaveBeenCalledOnce();
    rerender(<RichTextEditorImpl preset="comment" services={hostServices} />);
    expect(
      editor.view.someProp('handleKeyDown', (handle) =>
        handle(editor.view, new KeyboardEvent('keydown', ESCAPE)),
      ),
    ).toBeFalsy();
    expect(editorIn()).toBe(editor);
  });
});
