import type { Editor } from '@tiptap/core';
import { render, screen, waitFor, within } from '@testing-library/react';
import { Suspense } from 'react';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { page, userEvent } from 'vitest/browser';
import { RichTextEditor } from '../../index.ts';
import { createMemoryNetwork } from '../../testing/index.ts';
import type { EditorHostServices, NoteActions } from '../../types.ts';

/** Real Chromium: the selection toolbar over a real selection (UI5 A4). */

const TIMEOUT = { timeout: 15000 };

beforeAll(async () => {
  await page.viewport(1280, 800);
});
const MAYA = { id: 'user-maya-ortiz', name: 'Maya Ortiz' };

async function mountNote(options: { readOnly?: boolean; actions?: NoteActions } = {}) {
  const net = createMemoryNetwork();
  const services: EditorHostServices = {
    searchRefs: () => Promise.resolve([]),
    searchPeople: () => Promise.resolve([]),
    renderChip: (ref) => <a href={`/r/${ref}`}>{ref}</a>,
    openRef: vi.fn(),
  };
  const tree = (readOnly: boolean) => (
    <Suspense fallback={<p>loading</p>}>
      <div style={{ width: 720, margin: '0 auto', padding: '120px 0 200px 80px' }}>
        <RichTextEditor
          preset="note"
          ariaLabel="Note"
          services={services}
          readOnly={readOnly}
          {...(options.actions === undefined ? {} : { noteActions: options.actions })}
          collab={{ docRef: 'N-1', connect: net.connect, user: MAYA }}
        />
      </div>
    </Suspense>
  );
  const view = render(tree(false));
  const box = await screen.findByRole('textbox', { name: 'Note' }, TIMEOUT);
  const editor = (box as unknown as { editor: Editor }).editor;
  await waitFor(() => {
    expect(box).toHaveAttribute('aria-readonly', 'false');
  }, TIMEOUT);
  editor.commands.setContent('<p>Alpha</p><p>Bravo words here</p>');
  if (options.readOnly === true) {
    view.rerender(tree(true));
    await waitFor(() => {
      expect(box).toHaveAttribute('aria-readonly', 'true');
    }, TIMEOUT);
  }
  return { box, editor };
}

const toolbar = (): HTMLElement => screen.getByRole('toolbar', { name: 'Text formatting' });
const shown = (): boolean => {
  const el = document.querySelector<HTMLElement>('.fmt');
  return el !== null && getComputedStyle(el).visibility === 'visible';
};
const button = (name: string): HTMLElement => within(toolbar()).getByRole('button', { name });

/** Selects the word "Alpha" (a real focus and selection in Chromium), and waits for the toolbar. */
async function selectAlpha(box: HTMLElement): Promise<void> {
  const editor = (box as unknown as { editor: Editor }).editor;
  await userEvent.click(box.children[0] as HTMLElement);
  editor.commands.setTextSelection({ from: 1, to: 6 });
  await waitFor(() => {
    expect(shown()).toBe(true);
  }, TIMEOUT);
}

describe('the selection toolbar', () => {
  it('shows every control under a selected word, below it', async () => {
    const { box } = await mountNote({ actions: { comment: vi.fn(), turnIntoTask: vi.fn() } });
    await selectAlpha(box);
    for (const name of [
      'Text',
      'Bold',
      'Italic',
      'Underline',
      'Strikethrough',
      'Inline code',
      'Link',
      'Highlight',
      'Clear formatting',
      'Comment',
      'Turn into task',
    ]) {
      expect(button(name)).toBeVisible();
    }
    const t = toolbar().getBoundingClientRect();
    const word = (box.children[0] as HTMLElement).getBoundingClientRect();
    expect(t.top).toBeGreaterThanOrEqual(word.bottom);
    expect(t.width).toBeGreaterThanOrEqual(260);
  });

  it.each([
    ['Bold', 'bold'],
    ['Italic', 'italic'],
    ['Underline', 'underline'],
    ['Strikethrough', 'strike'],
    ['Inline code', 'code'],
    ['Highlight', 'highlight'],
  ])('%s toggles the %s mark', async (name, mark) => {
    const { box, editor } = await mountNote();
    await selectAlpha(box);
    await userEvent.click(button(name));
    await waitFor(() => {
      expect(editor.isActive(mark)).toBe(true);
      expect(button(name)).toHaveAttribute('aria-pressed', 'true');
    });
    await userEvent.click(button(name));
    await waitFor(() => {
      expect(editor.isActive(mark)).toBe(false);
    });
  });

  it('Clear formatting removes all marks', async () => {
    const { box, editor } = await mountNote();
    await selectAlpha(box);
    await userEvent.click(button('Bold'));
    await userEvent.click(button('Italic'));
    await waitFor(() => {
      expect(editor.isActive('bold') && editor.isActive('italic')).toBe(true);
    });
    await userEvent.click(button('Clear formatting'));
    await waitFor(() => {
      expect(editor.isActive('bold') || editor.isActive('italic')).toBe(false);
    });
  });

  it('Link: Enter applies the link, an empty value removes it, Escape cancels', async () => {
    const { box, editor } = await mountNote();
    await selectAlpha(box);
    await userEvent.click(button('Link'));
    const field = await screen.findByRole('textbox', { name: 'Link URL' });
    await waitFor(() => {
      expect(field).toHaveFocus();
    });
    await userEvent.keyboard('https://example.com/a{Enter}');
    await waitFor(() => {
      expect(editor.getAttributes('link')['href']).toBe('https://example.com/a');
    });
    await waitFor(() => {
      expect(screen.queryByRole('textbox', { name: 'Link URL' })).toBeNull();
    });
    // remove it again with an empty value
    await userEvent.click(button('Link'));
    const again = await screen.findByRole('textbox', { name: 'Link URL' });
    expect(again).toHaveValue('https://example.com/a');
    await userEvent.clear(again);
    await userEvent.keyboard('{Enter}');
    await waitFor(() => {
      expect(editor.isActive('link')).toBe(false);
    });
    // Escape cancels
    await userEvent.click(button('Link'));
    await screen.findByRole('textbox', { name: 'Link URL' });
    await userEvent.keyboard('https://example.com/b{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('textbox', { name: 'Link URL' })).toBeNull();
    });
    expect(editor.isActive('link')).toBe(false);
  });

  it('refuses an address that is not allowed and keeps the field open', async () => {
    const { box, editor } = await mountNote();
    await selectAlpha(box);
    await userEvent.click(button('Link'));
    await screen.findByRole('textbox', { name: 'Link URL' });
    await userEvent.keyboard('javascript:alert(1){Enter}');
    expect(await screen.findByRole('alert')).toBeVisible();
    expect(editor.isActive('link')).toBe(false);
  });

  it('Comment and Turn into task get the selected text', async () => {
    const comment = vi.fn();
    const turnIntoTask = vi.fn();
    const { box } = await mountNote({ actions: { comment, turnIntoTask } });
    await selectAlpha(box);
    await userEvent.click(button('Comment'));
    expect(comment).toHaveBeenCalledWith('Alpha');
    await waitFor(() => {
      expect(shown()).toBe(false);
    }, TIMEOUT);
    await selectAlpha(box);
    await userEvent.click(button('Turn into task'));
    expect(turnIntoTask).toHaveBeenCalledWith('Alpha');
    await waitFor(() => {
      expect(shown()).toBe(false);
    }, TIMEOUT);
  });

  it('hides when focus moves to an outside field and shows again on a new selection', async () => {
    const { box, editor } = await mountNote({ actions: { comment: vi.fn() } });
    const outside = document.createElement('input');
    outside.setAttribute('aria-label', 'Outside');
    document.body.append(outside);
    await selectAlpha(box);
    outside.focus();
    await waitFor(() => {
      expect(shown()).toBe(false);
    }, TIMEOUT);
    await userEvent.click(box.children[0] as HTMLElement);
    editor.commands.setTextSelection({ from: 1, to: 6 });
    await waitFor(() => {
      expect(shown()).toBe(true);
    }, TIMEOUT);
    outside.remove();
  });

  it('stays open while focus is in the link field', async () => {
    const { box } = await mountNote();
    await selectAlpha(box);
    await userEvent.click(button('Link'));
    const field = await screen.findByRole('textbox', { name: 'Link URL' });
    await waitFor(() => {
      expect(field).toHaveFocus();
    });
    expect(shown()).toBe(true);
  });

  it('missing actions hide Comment and Turn into task', async () => {
    const { box } = await mountNote({ actions: { turnIntoTask: vi.fn() } });
    await selectAlpha(box);
    expect(within(toolbar()).queryByRole('button', { name: 'Comment' })).toBeNull();
    expect(button('Turn into task')).toBeVisible();
  });

  it('"Text ›" opens the slash menu in turn-into mode and hides the toolbar', async () => {
    const { box, editor } = await mountNote();
    await selectAlpha(box);
    await userEvent.click(button('Text'));
    const list = await screen.findByRole('listbox', { name: 'Blocks' }, TIMEOUT);
    expect(within(list).getByRole('option', { name: /Heading 1/ })).toBeVisible();
    expect(within(list).queryByRole('option', { name: /Divider/ })).toBeNull();
    await waitFor(() => {
      expect(shown()).toBe(false);
    });
    await userEvent.click(within(list).getByRole('option', { name: /Heading 2/ }));
    await waitFor(() => {
      expect(editor.state.doc.child(0).type.name).toBe('heading');
    });
    expect(editor.state.doc.child(0).textContent).toBe('Alpha');
  });

  it('is not shown for a collapsed selection', async () => {
    const { box } = await mountNote();
    await userEvent.click(box.children[0] as HTMLElement);
    await new Promise((resolve) => setTimeout(resolve, 400));
    expect(shown()).toBe(false);
  });

  it('is not shown when the page is read-only', async () => {
    const { box } = await mountNote({ readOnly: true });
    await userEvent.dblClick(box.children[0] as HTMLElement);
    await new Promise((resolve) => setTimeout(resolve, 400));
    expect(document.querySelector('.fmt')).toBeNull();
  });
});
