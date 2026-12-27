import { act, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';
import { resetPaletteLoader } from './preload';
import { usePaletteStore } from './store';

const chunk = vi.hoisted(() => ({ broken: true }));

vi.mock('./Palette', async (importOriginal) => {
  if (chunk.broken) throw new Error('Failed to fetch dynamically imported module');
  return importOriginal();
});

beforeEach(() => {
  chunk.broken = true;
  resetPaletteLoader();
});
afterEach(() => {
  vi.restoreAllMocks();
  usePaletteStore.setState({ open: false, invoker: null });
});

describe('a palette chunk that fails to load', () => {
  it('@SHL-FR-10 shows an inline alert on open and keeps the frame', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    await renderApp('/tasks', { services: createFixtureServices({ role: 'admin' }) });
    act(() => {
      usePaletteStore.getState().openPalette();
    });
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load this part');
    expect(screen.getByRole('link', { name: /Tasks/ })).toBeVisible();
    expect(screen.queryByText(/Something broke/)).toBeNull();
  });

  it('@SHL-FR-10 a failed palette closed with Ctrl K opens again once the chunk loads', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    await renderApp('/tasks', { services: createFixtureServices({ role: 'admin' }) });
    act(() => {
      usePaletteStore.getState().openPalette();
    });
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load this part');
    act(() => {
      usePaletteStore.getState().closePalette();
    });
    expect(screen.queryByText('Could not load this part.')).toBeNull();
    chunk.broken = false;
    act(() => {
      usePaletteStore.getState().openPalette();
    });
    expect(
      await screen.findByRole('combobox', { name: 'Search or run a command' }),
    ).toBeInTheDocument();
    expect(screen.queryByText('Could not load this part.')).toBeNull();
  });
});
