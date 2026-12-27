import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it } from 'vitest';
import { usePaletteStore } from '@/shell/palette/store';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';

beforeEach(() => {
  localStorage.clear();
  usePaletteStore.setState({ open: false, invoker: null });
});

const options = () =>
  within(screen.getByRole('listbox', { name: 'Results' })).queryAllByRole('option');
const activeOption = (box: HTMLElement) => {
  const id = box.getAttribute('aria-activedescendant');
  return id ? document.getElementById(id) : null;
};

/** The server answers after 400 ms, as a slow one would. */
async function openSlow() {
  const user = userEvent.setup();
  const app = await renderApp('/tasks', {
    services: createFixtureServices({ role: 'admin', searchDelayMs: 400 }),
  });
  await user.keyboard('{Control>}k{/Control}');
  const box = await screen.findByRole('combobox', { name: 'Search or run a command' });
  await waitFor(() => {
    expect(box).toHaveFocus();
  });
  return { user, box, ...app };
}

describe('palette selection while server results arrive (journey)', () => {
  it('@SHL-FR-13 the row selected before the results arrive stays selected, and Enter opens it', async () => {
    const { user, box, router } = await openSlow();
    await user.type(box, 'ccount');
    // Local matches are there at once, the server's task group is not.
    await screen.findByRole('option', { name: /Open account pool/ });
    expect(screen.queryByRole('group', { name: 'Tasks' })).toBeNull();

    // The pool command is the only local match besides "Search for": move off it and back, so the
    // selection is the person's own and not the default first row.
    await user.keyboard('{ArrowDown}{ArrowUp}');
    const chosen = activeOption(box);
    expect(chosen).toHaveTextContent('Open account pool');
    const before = options().indexOf(chosen as HTMLElement);

    // The task group arrives above the selected row; the selection does not move to another row.
    await screen.findByRole('group', { name: 'Tasks' }, { timeout: 3000 });
    expect(activeOption(box)).toBe(chosen);
    expect(activeOption(box)).toHaveTextContent('Open account pool');
    expect(options().indexOf(chosen as HTMLElement)).toBeGreaterThan(before);
    expect(chosen).toHaveAttribute('aria-selected', 'true');

    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/admin/threads.pool');
    });
    expect(screen.queryByRole('dialog', { name: 'Command palette' })).toBeNull();
  });

  it('@SHL-FR-13 with no arrow press the first row stays selected as results arrive', async () => {
    const { user, box } = await openSlow();
    await user.type(box, 'ccount');
    await screen.findByRole('option', { name: /Open account pool/ });
    const firstBefore = options()[0];
    expect(firstBefore).toHaveTextContent('Open account pool');
    expect(activeOption(box)).toBe(firstBefore);

    await screen.findByRole('group', { name: 'Tasks' }, { timeout: 3000 });
    // The task group now leads the list, and the first row is the selected one.
    const firstAfter = options()[0];
    expect(firstAfter).not.toBe(firstBefore);
    expect(firstAfter).toHaveTextContent(/^T-\d+/);
    expect(activeOption(box)).toBe(firstAfter);
    expect(firstAfter).toHaveAttribute('aria-selected', 'true');
  });
});
