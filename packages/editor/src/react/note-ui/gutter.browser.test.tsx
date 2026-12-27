import type { Editor } from '@tiptap/core';
import { render, screen, waitFor } from '@testing-library/react';
import { Suspense } from 'react';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { page, userEvent } from 'vitest/browser';
import { RichTextEditor } from '../../index.ts';
import { createMemoryNetwork } from '../../testing/index.ts';
import { MOD_KEY } from '../../test/browser-utils.ts';
import type { EditorHostServices } from '../../types.ts';

/** Real Chromium: the block gutter, dragging and moving blocks with the keyboard (UI5 A3). */

const TIMEOUT = { timeout: 15000 };

// The gutter is hidden under 640 px (the mockup has no hover gutter on phones), and the default
// browser viewport is a phone.
beforeAll(async () => {
  await page.viewport(1280, 800);
});
const MAYA = { id: 'user-maya-ortiz', name: 'Maya Ortiz' };

async function mountNote(readOnly = false) {
  const net = createMemoryNetwork();
  const services: EditorHostServices = {
    searchRefs: () => Promise.resolve([]),
    searchPeople: () => Promise.resolve([]),
    renderChip: (ref) => <a href={`/r/${ref}`}>{ref}</a>,
    openRef: vi.fn(),
  };
  const tree = (ro: boolean) => (
    <Suspense fallback={<p>loading</p>}>
      <div style={{ width: 720, margin: '0 auto', padding: '0 0 0 80px' }}>
        <RichTextEditor
          preset="note"
          ariaLabel="Note"
          services={services}
          readOnly={ro}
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
  editor.commands.setContent('<p>Alpha</p><p>Bravo</p><p>Charlie</p><p>Delta</p>');
  if (readOnly) {
    view.rerender(tree(true));
    await waitFor(() => {
      expect(box).toHaveAttribute('aria-readonly', 'true');
    }, TIMEOUT);
  }
  const texts = (): string[] =>
    editor.state.doc.children.filter((n) => n.textContent !== '').map((n) => n.textContent);
  return { ...view, box, editor, texts };
}

const gutter = (): HTMLElement | null => document.querySelector('.blk-gutter');
const block = (box: HTMLElement, index: number): HTMLElement => box.children[index] as HTMLElement;
const visible = (el: HTMLElement | null): boolean =>
  el !== null &&
  getComputedStyle(el).visibility !== 'hidden' &&
  el.getBoundingClientRect().width > 0;

describe('the block gutter', () => {
  it('hovering a block shows "+" and the grip beside it', async () => {
    const { box } = await mountNote();
    await userEvent.hover(block(box, 1));
    await waitFor(() => {
      expect(visible(gutter())).toBe(true);
    }, TIMEOUT);
    expect(screen.getByRole('button', { name: 'Add a block below' })).toBeVisible();
    expect(screen.getByRole('img', { name: 'Drag to move' })).toBeVisible();
    // left of the block, level with its first line
    const g = (gutter() as HTMLElement).getBoundingClientRect();
    const b = block(box, 1).getBoundingClientRect();
    expect(g.right).toBeLessThanOrEqual(b.left + 1);
    expect(g.right).toBeGreaterThan(b.left - 8);
    expect(Math.abs(g.top + 12 - (b.top + b.height / 2))).toBeLessThan(10);
  });

  it('"+" inserts an empty paragraph below, focuses it and opens the slash menu', async () => {
    const { box, editor, texts } = await mountNote();
    await userEvent.hover(block(box, 1));
    const plus = await screen.findByRole('button', { name: 'Add a block below' }, TIMEOUT);
    await waitFor(() => {
      expect(visible(gutter())).toBe(true);
    }, TIMEOUT);
    await userEvent.click(plus);
    await waitFor(() => {
      expect(editor.state.doc.child(2).textContent).toBe('');
      expect(editor.state.doc.child(2).type.name).toBe('paragraph');
    });
    expect(texts()).toEqual(['Alpha', 'Bravo', 'Charlie', 'Delta']);
    expect(editor.state.selection.$from.parent).toBe(editor.state.doc.child(2));
    expect(box).toHaveFocus();
    expect(await screen.findByRole('listbox', { name: 'Blocks' }, TIMEOUT)).toBeVisible();
  });

  it('dragging the grip below the third block moves the block', async () => {
    const { box, texts } = await mountNote();
    await userEvent.hover(block(box, 0));
    const grip = await screen.findByRole('img', { name: 'Drag to move' }, TIMEOUT);
    await waitFor(() => {
      expect(visible(gutter())).toBe(true);
    }, TIMEOUT);
    // dropped on the top edge of the fourth block: between Charlie and Delta
    await userEvent.dragAndDrop(grip, block(box, 3), { targetPosition: { x: 20, y: 2 } });
    await waitFor(() => {
      expect(texts()).toEqual(['Bravo', 'Charlie', 'Alpha', 'Delta']);
    }, TIMEOUT);
  });

  it('has no gutter when read-only', async () => {
    const { box } = await mountNote(true);
    await userEvent.hover(block(box, 1));
    expect(document.querySelector('.blk-gutter')).toBeNull();
  });
});

describe('moving blocks with the keyboard', () => {
  const chord = (key: 'ArrowUp' | 'ArrowDown'): string =>
    `{${MOD_KEY}>}{Shift>}{${key}}{/Shift}{/${MOD_KEY}}`;
  const caretIn = (editor: Editor): string => editor.state.selection.$from.parent.textContent;

  it('Mod-Shift-ArrowDown moves the block below the next one, the caret stays in it; ArrowUp moves it back', async () => {
    const { box, editor, texts } = await mountNote();
    await userEvent.click(block(box, 1));
    await userEvent.keyboard(chord('ArrowDown'));
    await waitFor(() => {
      expect(texts()).toEqual(['Alpha', 'Charlie', 'Bravo', 'Delta']);
    });
    expect(caretIn(editor)).toBe('Bravo');
    await userEvent.keyboard(chord('ArrowUp'));
    await waitFor(() => {
      expect(texts()).toEqual(['Alpha', 'Bravo', 'Charlie', 'Delta']);
    });
    expect(caretIn(editor)).toBe('Bravo');
  });

  it('does nothing at the edges', async () => {
    const { box, editor, texts } = await mountNote();
    await userEvent.click(block(box, 0));
    await userEvent.keyboard(chord('ArrowUp'));
    expect(texts()).toEqual(['Alpha', 'Bravo', 'Charlie', 'Delta']);
    expect(caretIn(editor)).toBe('Alpha');
    await userEvent.click(block(box, 3));
    await userEvent.keyboard(chord('ArrowDown'));
    // the schema keeps a trailing paragraph, so Delta may pass it; Alpha..Charlie stay put
    expect(texts().slice(0, 3)).toEqual(['Alpha', 'Bravo', 'Charlie']);
  });

  it('moves a list item within its list', async () => {
    const { box, editor } = await mountNote();
    editor.commands.setContent('<ul><li><p>One</p></li><li><p>Two</p></li></ul><p>After</p>');
    await userEvent.click(box.querySelector('li') as HTMLElement);
    await userEvent.keyboard(chord('ArrowDown'));
    await waitFor(() => {
      expect(editor.state.doc.child(0).child(0).textContent).toBe('Two');
    });
    expect(editor.state.doc.child(0).child(1).textContent).toBe('One');
    expect(caretIn(editor)).toBe('One');
    expect(editor.state.doc.child(1).textContent).toBe('After');
  });

  it('does nothing when read-only', async () => {
    const { box, texts } = await mountNote(true);
    await userEvent.click(block(box, 1));
    await userEvent.keyboard(chord('ArrowDown'));
    expect(texts()).toEqual(['Alpha', 'Bravo', 'Charlie', 'Delta']);
  });
});
