import { configure, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { mockNotes } from '@/mocks/notes';
import { open, setupNotesWorld } from './harness';

/*
 * "Attach a page" from another entity (WK2b F3, D13): `/notes?attach=T-1` searches pages and
 * attaches the chosen one. `/notes?new=1&attach=T-1` creates a page with `attach_to`.
 */
setupNotesWorld();
beforeAll(() => {
  // The dialog opens over a real page now, and the first test of a file loads the editor chunk.
  configure({ asyncUtilTimeout: 5000 });
  vi.setConfig({ testTimeout: 15_000 });
});

const lastWrite = () => mockNotes.writes.at(-1);

describe('Attach a page to T-1', () => {
  it('opens a dialog that keeps only pages, attaches the chosen one and confirms', async () => {
    const user = userEvent.setup();
    const { router } = await open('/notes?attach=T-1');
    const dialog = await screen.findByRole('dialog', { name: 'Attach a page to T-1' });
    await user.type(within(dialog).getByRole('combobox', { name: 'Search for a ref' }), 'pricing');
    const options = await within(dialog).findAllByRole('option');
    // Only pages: the search also finds a task and a meeting about pricing.
    expect(options.map((o) => within(o).getByText(/^N-\d+$/).textContent)).toEqual(['N-2']);
    await user.click(options[0] as HTMLElement);
    expect(await within(dialog).findByRole('status')).toHaveTextContent('Attached N-2 to T-1');
    expect(lastWrite()).toMatchObject({
      method: 'POST',
      path: '/api/v1/notes/N-2:attach',
      body: { target: 'T-1' },
    });
    expect(mockNotes.notes.get('N-2')?.attached).toContain('T-1');
    const link = within(dialog).getByRole('link', { name: 'Open T-1' });
    expect(link).toHaveAttribute('href', '/r/T-1');
    await user.click(within(dialog).getByRole('button', { name: 'Done' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(router.state.location.search).toEqual({});
  });

  it('shows the server’s detail when the attach is refused', async () => {
    const user = userEvent.setup();
    await open('/notes?attach=T-1');
    const dialog = await screen.findByRole('dialog', { name: 'Attach a page to T-1' });
    mockNotes.failWrites = { status: 422, times: 1, detail: 'A page attaches to at most 20 refs.' };
    await user.type(within(dialog).getByRole('combobox', { name: 'Search for a ref' }), 'pricing');
    await user.click(await within(dialog).findByRole('option'));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'A page attaches to at most 20 refs.',
    );
  });

  it('opens no dialog for an invalid ref, and none beside the new-page dialog', async () => {
    await open('/notes?attach=not-a-ref');
    await screen.findByRole('navigation', { name: 'Breadcrumbs' });
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('creates a page with attach_to for ?new=1&attach=T-1', async () => {
    const user = userEvent.setup();
    const { router } = await open('/notes?new=1&attach=T-1');
    const dialog = await screen.findByRole('dialog', { name: 'New page' });
    expect(screen.queryByRole('dialog', { name: /Attach a page/ })).toBeNull();
    expect(within(dialog).getByText('Attached to T-1')).toBeInTheDocument();
    await waitFor(() => {
      expect(within(dialog).getByRole('button', { name: 'Create page' })).toBeEnabled();
    });
    await user.click(within(dialog).getByRole('button', { name: 'Create page' }));
    await waitFor(() => {
      expect(lastWrite()?.body).toMatchObject({ attach_to: ['T-1'] });
    });
    // The page behind the dialog is a real page now, so the first mount takes a moment.
    await waitFor(
      () => {
        expect(router.state.location.pathname).toMatch(/^\/notes\/N-\d+$/);
      },
      { timeout: 5000 },
    );
  });
});
