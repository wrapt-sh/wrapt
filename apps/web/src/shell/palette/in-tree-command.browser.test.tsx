import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createFixtureModules } from '@/test/fixtures/modules';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';
import type { SearchRowProps } from '../sdk';
import { useCommand } from './commands-store';
import { usePaletteStore } from './store';

beforeEach(() => {
  localStorage.clear();
  usePaletteStore.setState({ open: false, invoker: null });
});
afterEach(() => {
  vi.restoreAllMocks();
});

describe('a component inside the palette tree that calls useCommand', () => {
  it('is rejected in development and cannot make the palette loop', async () => {
    let renders = 0;
    function LoopyRow({ item }: SearchRowProps) {
      renders += 1;
      // A circuit breaker, so a regression fails instead of freezing the run.
      if (renders > 300) throw new Error('loop broken at 300 renders');
      useCommand({ id: `probe.row.${item.ref}`, title: 'Probe row', run: () => undefined });
      return <span data-testid="loopy-row">{item.ref}</span>;
    }
    const modules = createFixtureModules().map((m) =>
      m.id === 'tasks' ? { ...m, search: { task: LoopyRow } } : m,
    );
    const errors = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const user = userEvent.setup();
    await renderApp('/tasks', {
      services: createFixtureServices({ role: 'admin', modules }),
    });
    await user.keyboard('{Control>}k{/Control}');
    const box = await screen.findByRole('combobox', { name: 'Search or run a command' });
    await waitFor(() => {
      expect(box).toHaveFocus();
    });
    await user.type(box, 'kestrel');
    // In development the registration is rejected and the palette's boundary shows its notice.
    await screen.findByText('Could not load this part.');
    await new Promise((resolve) => setTimeout(resolve, 300));
    const settled = renders;
    await new Promise((resolve) => setTimeout(resolve, 500));
    expect(renders).toBe(settled);
    expect(renders).toBeLessThan(50);
    expect(
      errors.mock.calls.some((call) =>
        call.some((arg) => String(arg).includes('must not register commands')),
      ),
    ).toBe(true);
  }, 15_000);
});
