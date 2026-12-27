import { act, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';
import { useHelpStore } from './help-store';

vi.mock('./HelpSheet', () => {
  throw new Error('Failed to fetch dynamically imported module');
});

afterEach(() => {
  vi.restoreAllMocks();
  useHelpStore.setState({ open: false });
});

describe('a help sheet chunk that fails to load', () => {
  it('@SHL-FR-13 shows an inline alert and keeps the frame', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    await renderApp('/tasks', { services: createFixtureServices({ role: 'admin' }) });
    act(() => {
      useHelpStore.getState().openHelp();
    });
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load this part');
    expect(screen.getByRole('link', { name: /Tasks/ })).toBeVisible();
    expect(screen.queryByText(/Something broke/)).toBeNull();
  });
});
