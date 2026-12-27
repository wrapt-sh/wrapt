import type { Editor } from '@tiptap/core';
import { render, screen, waitFor, within } from '@testing-library/react';
import { Suspense } from 'react';
import { beforeAll, describe, expect, it } from 'vitest';
import { page, userEvent } from 'vitest/browser';
import { isInsideEditorSurface, RichTextEditor } from '../../index.ts';
import type { EditorHostServices } from '../../types.ts';

/** Real Chromium: floating chrome on the description preset (ADR-0027 amendment). */

const TIMEOUT = { timeout: 15000 };

beforeAll(async () => {
  await page.viewport(1280, 800);
});

const services: EditorHostServices = {
  searchRefs: () => Promise.resolve([]),
  searchPeople: () => Promise.resolve([]),
  renderChip: (ref) => <a href={`/r/${ref}`}>{ref}</a>,
  openRef: () => undefined,
};

async function mountDescription() {
  render(
    <Suspense fallback={<p>loading</p>}>
      <div style={{ width: 720, margin: '0 auto', padding: '120px 0 200px 80px' }}>
        <RichTextEditor
          preset="description"
          chrome="floating"
          ariaLabel="Description"
          services={services}
        />
        <button type="button">Elsewhere</button>
      </div>
    </Suspense>,
  );
  const box = await screen.findByRole('textbox', { name: 'Description' }, TIMEOUT);
  const editor = (box as unknown as { editor: Editor }).editor;
  await waitFor(() => {
    expect(box).toHaveAttribute('aria-readonly', 'false');
  }, TIMEOUT);
  editor.commands.setContent('<p>Alpha</p><p>Bravo words here</p>');
  return { box, editor };
}

const toolbar = (): HTMLElement => screen.getByRole('toolbar', { name: 'Text formatting' });
const shown = (): boolean => {
  const el = document.querySelector<HTMLElement>('.fmt');
  return el !== null && getComputedStyle(el).visibility === 'visible';
};

async function selectAlpha(box: HTMLElement, editor: Editor): Promise<void> {
  await userEvent.click(box.children[0] as HTMLElement);
  editor.commands.setTextSelection({ from: 1, to: 6 });
  await waitFor(() => {
    expect(shown()).toBe(true);
  }, TIMEOUT);
}

describe('floating description editor', () => {
  it('has no permanent toolbar until text is selected, then shows the selection toolbar', async () => {
    const { box, editor } = await mountDescription();
    expect(screen.queryByRole('group', { name: 'Formatting' })).toBeNull();
    await selectAlpha(box, editor);
    expect(within(toolbar()).getByRole('button', { name: 'Bold' })).toBeVisible();
    expect(isInsideEditorSurface(toolbar())).toBe(true);
  });

  it('the link field is part of the editing surface while it holds focus', async () => {
    const { box, editor } = await mountDescription();
    await selectAlpha(box, editor);
    await userEvent.click(within(toolbar()).getByRole('button', { name: 'Link' }));
    const field = await screen.findByRole('textbox', { name: 'Link URL' });
    await waitFor(() => {
      expect(field).toHaveFocus();
    });
    expect(isInsideEditorSurface(field)).toBe(true);
    expect(isInsideEditorSurface(document.activeElement)).toBe(true);
    expect(isInsideEditorSurface(screen.getByRole('button', { name: 'Elsewhere' }))).toBe(false);
  });

  it('"Text" in the selection toolbar offers only the blocks the description allows', async () => {
    const { box, editor } = await mountDescription();
    await selectAlpha(box, editor);
    await userEvent.click(within(toolbar()).getByRole('button', { name: 'Text' }));
    const list = await screen.findByRole('listbox', { name: 'Blocks' }, TIMEOUT);
    const names = within(list)
      .getAllByRole('option')
      .map((o) => o.querySelector('.sl-label')?.textContent);
    expect(names).toContain('Heading 2');
    expect(names).not.toContain('Heading 1');
    expect(names).not.toContain('Callout');
    expect(names).not.toContain('Toggle list');
    expect(isInsideEditorSurface(list)).toBe(true);
  });

  it('"/" opens the slash menu', async () => {
    const { box, editor } = await mountDescription();
    await userEvent.click(box.children[1] as HTMLElement);
    editor.commands.setContent('<p></p>');
    editor.commands.focus('end');
    await userEvent.keyboard('/');
    const list = await screen.findByRole('listbox', { name: 'Blocks' }, TIMEOUT);
    expect(within(list).queryByRole('option', { name: /Heading 1/ })).toBeNull();
    expect(within(list).getByRole('option', { name: /Heading 2/ })).toBeVisible();
  });
});
