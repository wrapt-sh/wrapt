import { render, screen, waitFor } from '@testing-library/react';
import { Suspense } from 'react';
import { expect, it, vi } from 'vitest';
import { userEvent } from 'vitest/browser';
import { RichTextEditor } from './index.ts';
import { MOD_KEY } from './test/browser-utils.ts';
import type { EditorHostServices } from './types.ts';

const TIMEOUT = { timeout: 15000 };

it('comment: picks a [[T-1]] chip and finalises a typed @maya before Mod-Enter submits', async () => {
  const onSubmit = vi.fn<(markdown: string) => void>();
  const searchRefs = vi.fn<EditorHostServices['searchRefs']>(() =>
    Promise.resolve([{ ref: 'T-1', kind: 'task', title: 'Example task' }]),
  );
  const services: EditorHostServices = {
    searchRefs,
    searchPeople: () => Promise.resolve([]),
    renderChip: (ref) => <a href={`/r/${ref}`}>{ref}</a>,
    openRef: vi.fn(),
  };
  render(
    <Suspense fallback={<p>Loading</p>}>
      <RichTextEditor preset="comment" services={services} onSubmit={onSubmit} />
    </Suspense>,
  );
  const box = await screen.findByRole('textbox', { name: 'Comment' }, TIMEOUT);
  await userEvent.click(box);
  // `[[` is user-event's escape for one `[`. A query makes the existing picker search.
  await userEvent.keyboard('See [[[[smp');
  await screen.findByRole('option', { name: /T-1.*Example task/ }, TIMEOUT);
  expect(searchRefs).toHaveBeenLastCalledWith('smp', expect.any(AbortSignal));
  await userEvent.keyboard('{Enter}');
  await userEvent.keyboard(' thanks @maya');
  await userEvent.keyboard(`{${MOD_KEY}>}{Enter}{/${MOD_KEY}}`);
  await waitFor(() => {
    expect(onSubmit).toHaveBeenCalledExactlyOnceWith('See [[T-1]] thanks @maya\n');
  }, TIMEOUT);
  expect(box.querySelector('[data-type="mention"][data-handle="maya"]')).not.toBeNull();
});
