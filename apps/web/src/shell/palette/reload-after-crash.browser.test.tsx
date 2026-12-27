import { act, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createFixtureModules } from '@/test/fixtures/modules';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';
import type { SearchRowProps } from '../sdk';
import { usePaletteStore } from './store';

// Regression for B14, B15 and B17. Before the fix, `Palette.reset()` wrapped the palette's
// already settled, cached promise in a new `lazy`, and React 19 looped synchronously forever
// (the tab froze). A synchronous loop cannot be raced against a timer, so a regression shows as
// a hung browser run: keep the per-test timeouts short and run the file under a process timeout.

beforeEach(() => {
  localStorage.clear();
  usePaletteStore.setState({ open: false, invoker: null });
});
afterEach(() => {
  vi.restoreAllMocks();
});

const COMBOBOX = { name: 'Search or run a command' };

function crashingModules(state: { fail: boolean }) {
  function BadRow({ item }: SearchRowProps) {
    if (state.fail) throw new Error('row error');
    return <span>{item.ref}</span>;
  }
  return createFixtureModules().map((m) =>
    m.id === 'tasks' ? { ...m, search: { task: BadRow } } : m,
  );
}

async function crashPalette(state: { fail: boolean }) {
  vi.spyOn(console, 'error').mockImplementation(() => undefined);
  const user = userEvent.setup();
  await renderApp('/tasks', {
    services: createFixtureServices({ role: 'admin', modules: crashingModules(state) }),
  });
  await user.keyboard('{Control>}k{/Control}');
  const box = await screen.findByRole('combobox', COMBOBOX);
  await user.type(box, 'kestrel');
  await screen.findByText('Could not load this part.');
  return user;
}

describe('the palette after a render error', () => {
  it('B17 Reload brings the palette back', async () => {
    const state = { fail: true };
    const user = await crashPalette(state);
    state.fail = false;
    await user.click(screen.getByRole('button', { name: 'Reload' }));
    expect(await screen.findByRole('combobox', COMBOBOX)).toBeVisible();
  }, 10_000);

  it('B14 closing and opening with Ctrl K shows the palette again', async () => {
    const state = { fail: true };
    const user = await crashPalette(state);
    state.fail = false;
    await user.keyboard('{Control>}k{/Control}'); // closes the failed overlay
    expect(screen.queryByText('Could not load this part.')).toBeNull();
    await user.keyboard('{Control>}k{/Control}');
    expect(await screen.findByRole('combobox', COMBOBOX)).toBeVisible();
  }, 10_000);

  it('B15 control: close and reopen without a crash', async () => {
    const user = userEvent.setup();
    await renderApp('/tasks', { services: createFixtureServices({ role: 'admin' }) });
    await user.keyboard('{Control>}k{/Control}');
    await user.type(await screen.findByRole('combobox', COMBOBOX), 'kestrel');
    await screen.findByTestId('task-search-row');
    await act(async () => {
      usePaletteStore.getState().closePalette();
      await Promise.resolve();
    });
    await act(async () => {
      usePaletteStore.getState().openPalette();
      await Promise.resolve();
    });
    expect(await screen.findByRole('combobox', COMBOBOX)).toBeVisible();
  }, 10_000);
});
