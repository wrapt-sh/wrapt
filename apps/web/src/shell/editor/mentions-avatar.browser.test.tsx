import { RichTextEditor, type EditorHostServices } from '@wrapt/editor';
import { render, screen, waitFor, within } from '@testing-library/react';
import { Suspense } from 'react';
import { describe, expect, it } from 'vitest';
import { userEvent } from 'vitest/browser';

describe('editor people row fidelity', () => {
  it('uses a small decorative avatar in the People autocomplete', async () => {
    const services: EditorHostServices = {
      searchRefs: () => Promise.resolve([]),
      searchPeople: () => Promise.resolve([{ user_id: 'tom', handle: '@tom', name: 'Tom Becker' }]),
      renderChip: () => null,
      openRef: () => undefined,
    };
    render(
      <Suspense fallback={null}>
        <RichTextEditor preset="comment" services={services} ariaLabel="Comment" />
      </Suspense>,
    );
    const editor = await screen.findByRole('textbox', { name: 'Comment' });
    await waitFor(() => expect(editor).toHaveAttribute('contenteditable', 'true'));
    await userEvent.click(editor);
    await userEvent.keyboard('@to');
    const people = await screen.findByRole('listbox', { name: 'People' });
    const row = await within(people).findByRole('option', { name: 'Tom Becker @tom' });
    expect(row.querySelector('[data-avatar]')).toHaveClass('size-5', 'text-[8.5px]');
    expect(row.querySelector('[data-avatar]')).toHaveAttribute('aria-hidden', 'true');
  });
});
