import type { Editor } from '@tiptap/core';
import { act, render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import RichTextEditorImpl from '../RichTextEditorImpl.tsx';
import { editorIn, makeServices } from '../test-utils.tsx';

async function mountWith(start: number): Promise<{ editor: Editor; container: HTMLElement }> {
  const view = render(<RichTextEditorImpl preset="note" services={makeServices()} />);
  await screen.findByRole('textbox');
  const editor = editorIn(view.container);
  act(() => {
    editor.commands.setContent({
      type: 'doc',
      content: [
        {
          type: 'orderedList',
          attrs: { start },
          content: [
            {
              type: 'listItem',
              content: [{ type: 'paragraph', content: [{ type: 'text', text: 'a' }] }],
            },
          ],
        },
      ],
    });
  });
  return { editor, container: view.container };
}

describe('ordered list numbering', () => {
  it('a list that starts at 3 resets the marker counter to 2', async () => {
    const { container } = await mountWith(3);
    const list = container.querySelector('ol') as HTMLElement;
    expect(list.getAttribute('style')).toContain('counter-reset: wrapt-item 2');
  });

  it('a list that starts at 1 gets no extra style', async () => {
    const { container } = await mountWith(1);
    const list = container.querySelector('ol') as HTMLElement;
    expect(list.getAttribute('style') ?? '').not.toContain('counter-reset');
  });
});
