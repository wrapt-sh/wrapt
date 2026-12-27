import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';
import { usePaletteStore } from './store';

beforeEach(() => {
  localStorage.clear();
  usePaletteStore.setState({ open: false, invoker: null });
});

describe('a failed entity search', () => {
  it('drops the previous query rows, says so politely, and keeps navigation usable', async () => {
    const base = createFixtureServices({ role: 'admin' });
    const services = {
      ...base,
      search: {
        search: (query: string, options?: Parameters<typeof base.search.search>[1]) =>
          query.trim() === 'kestrels' || query.trim() === 'tasks'
            ? Promise.reject(new Error('503'))
            : base.search.search(query, options),
      },
    };
    const user = userEvent.setup();
    const app = await renderApp('/', { services });
    await user.keyboard('{Control>}k{/Control}');
    const box = await screen.findByRole('combobox', { name: 'Search or run a command' });
    await waitFor(() => {
      expect(box).toHaveFocus();
    });

    await user.type(box, 'kestrel');
    await screen.findByTestId('task-search-row');

    await user.type(box, 's');
    const status = document.querySelector('[data-slot="command-status"]');
    await waitFor(() => {
      expect(status).toHaveTextContent('Search failed. Showing local results only.');
    });
    expect(screen.queryByTestId('task-search-row')).toBeNull();
    expect(status).toHaveAttribute('aria-live', 'polite');

    // Sighted users get the same words, visibly, outside the screen-reader-only region.
    const note = await screen.findByTestId('search-failed-note');
    expect(note).toHaveTextContent('Search failed. Showing local results only.');
    expect(note).toBeVisible();
    expect(note.closest('.sr-only')).toBeNull();
    expect(note.closest('[aria-live], [role="alert"], [role="status"]')).toBeNull();
    expect(note).not.toHaveAttribute('role');

    // A later successful search clears the visible note and brings the rows back.
    await user.clear(box);
    await user.type(box, 'kestrel');
    await screen.findByTestId('task-search-row');
    expect(screen.queryByTestId('search-failed-note')).toBeNull();

    // Local rows stay usable: the Tasks navigation row opens with Enter.
    await user.clear(box);
    await user.type(box, 'tasks');
    await screen.findByTestId('search-failed-note');
    await waitFor(() => {
      expect(status).toHaveTextContent('Search failed. Showing local results only.');
    });
    expect(screen.getByRole('option', { name: /Tasks/ })).toBeVisible();
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(app.router.state.location.pathname).toBe('/tasks');
    });
  });
});
