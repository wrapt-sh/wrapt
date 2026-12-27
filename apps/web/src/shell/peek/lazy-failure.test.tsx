import { screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';

vi.mock('./PeekDrawer', () => {
  throw new Error('Failed to fetch dynamically imported module');
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe('a peek chunk that fails to load', () => {
  it('@SHL-FR-23 shows an inline alert; the frame stays and RootError does not appear', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    await renderApp('/tasks?peek=T-205', { services: createFixtureServices({ role: 'admin' }) });
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load this part');
    expect(screen.getByRole('button', { name: 'Reload' })).toBeVisible();
    // The frame is intact.
    expect(screen.getByRole('link', { name: /Tasks/ })).toBeVisible();
    expect(screen.queryByText(/Something broke/i)).toBeNull();
  });
});
