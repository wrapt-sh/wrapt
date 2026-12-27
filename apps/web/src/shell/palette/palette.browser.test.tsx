import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it } from 'vitest';
import { assigned, FIXTURE_ASSIGN_COUNT } from '@/test/fixtures/commands';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';
import { renderLinks } from '@/test/render-links';
import { usePaletteStore } from './store';

beforeEach(() => {
  localStorage.clear();
  document.documentElement.removeAttribute('data-theme');
  usePaletteStore.setState({ open: false, invoker: null });
  assigned.length = 0;
  performance.clearMarks('palette:open');
});

const admin = () => createFixtureServices({ role: 'admin' });
const dialog = () => screen.findByRole('dialog', { name: 'Command palette' });
const input = () => screen.findByRole('combobox', { name: 'Search or run a command' });
const options = () =>
  within(screen.getByRole('listbox', { name: 'Results' })).queryAllByRole('option');
const active = (box: HTMLElement) => {
  const id = box.getAttribute('aria-activedescendant');
  return id ? document.getElementById(id) : null;
};
const chord = '{Control>}k{/Control}';

async function openIn(url: string, services = admin()) {
  const user = userEvent.setup();
  const app = await renderApp(url, { services });
  await user.keyboard(chord);
  const box = await input();
  await waitFor(() => {
    expect(box).toHaveFocus();
  });
  return { user, box, ...app };
}

describe('palette in Chromium', () => {
  it('@SHL-FR-10 Ctrl K opens it from a text field, the input has focus, Esc closes and returns focus', async () => {
    const user = userEvent.setup();
    await renderLinks(
      () => <input aria-label="Quick note" className="m-4 border border-line-2 p-1" />,
      { services: admin() },
    );
    const field = screen.getByRole('textbox', { name: 'Quick note' });
    await user.click(field);
    await user.keyboard(chord);
    const box = await input();
    await waitFor(() => {
      expect(box).toHaveFocus();
    });
    expect(await dialog()).toBeVisible();
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Command palette' })).toBeNull();
    });
    await waitFor(() => {
      expect(field).toHaveFocus();
    });
  });

  it('@SHL-FR-10 Esc returns focus to the view heading when nothing had focus', async () => {
    const user = userEvent.setup();
    await renderApp('/tasks', { services: admin() });
    await user.keyboard(chord);
    await input();
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Command palette' })).toBeNull();
    });
    await waitFor(() => {
      expect(document.activeElement).toBe(document.querySelector('[data-view-heading]'));
    });
  });

  it('@SHL-FR-10 the search button opens it and Esc brings focus back to the button', async () => {
    const user = userEvent.setup();
    await renderApp('/tasks', { services: admin() });
    const button = screen.getByRole('button', { name: /Search/ });
    await user.click(button);
    await input();
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(button).toHaveFocus();
    });
  });

  it('@SHL-FR-11 an empty query lists recent items (the visits on the server), then Go to', async () => {
    const services = admin();
    await services.api.recordVisit('T-205');
    const { box } = await openIn('/tasks', services);
    await screen.findByRole('group', { name: 'Recent' });
    expect(screen.getAllByRole('group').map((g) => g.getAttribute('aria-labelledby'))).toHaveLength(
      2,
    );
    expect(screen.getByRole('group', { name: 'Go to' })).toBeVisible();
    expect(active(box)).toHaveTextContent('Quality Check');
  });

  it('@SHL-FR-12 a ref puts that entity first', async () => {
    const { user, box } = await openIn('/tasks');
    await user.type(box, 'ab-14');
    await waitFor(() => {
      expect(screen.getByRole('group', { name: 'Reference' })).toHaveTextContent('AB-14');
    });
    expect(options()[0]).toHaveTextContent('AB-14');
    expect(active(box)).toBe(options()[0]);
  });

  it('a failed ref lookup settles (not busy), shows the failure, and Enter retries', async () => {
    let broken = true;
    const services = createFixtureServices({
      role: 'admin',
      failResolve: () => (broken ? new Error('503') : undefined),
    });
    const { user, box } = await openIn('/tasks', services);
    await user.type(box, 'T-205');
    const row = await screen.findByRole('option', { name: /T-205 · could not be looked up/ });
    await waitFor(() => {
      expect(box).not.toHaveAttribute('aria-busy', 'true');
    });
    broken = false;
    expect(active(box)).toBe(row);
    await user.keyboard('{Enter}');
    const title = (await services.refs.resolve('T-205')).title ?? '';
    expect(title).not.toBe('');
    await waitFor(() => {
      expect(screen.queryByRole('option', { name: /could not be looked up/ })).toBeNull();
      expect(screen.getByRole('option', { name: new RegExp(title) })).toBeVisible();
    });
    await waitFor(() => {
      expect(box).not.toHaveAttribute('aria-busy', 'true');
    });
  });

  it('@SHL-FR-12 a restricted ref reads "C-41 · no access" and never a title', async () => {
    const { user, box } = await openIn('/tasks', createFixtureServices({ role: 'member' }));
    await user.type(box, 'C-41');
    const row = await screen.findByRole('option', { name: /C-41 · no access/ });
    expect(row).toBeVisible();
  });

  it('@SHL-FR-12 a ref nobody can read says "Not found" without echoing it', async () => {
    const { user, box } = await openIn('/tasks', createFixtureServices({ role: 'guest' }));
    await user.type(box, 'C-41');
    const row = await screen.findByRole('option', { name: /Not found/ });
    expect(row).not.toHaveTextContent('C-41');
  });

  it('@SHL-FR-13 Enter on an entity opens the full page through /r/ and records a visit', async () => {
    const services = admin();
    const { user, box, router } = await openIn('/tasks', services);
    await user.type(box, 'kestrel');
    await screen.findByRole('group', { name: 'Tasks' });
    expect(active(box)).toHaveTextContent('Prep Kestrel intro');
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/tasks/T-226');
    });
    await waitFor(async () => {
      expect((await services.api.listVisits()).items.map((i) => i.ref)).toEqual(['T-226']);
    });
    expect(screen.queryByRole('dialog', { name: 'Command palette' })).toBeNull();
  });

  it('@SHL-FR-13 Enter on a hit with an anchor opens the page at that anchor and records the bare ref', async () => {
    const base = admin();
    const services = {
      ...base,
      search: {
        search: async (...args: Parameters<typeof base.search.search>) => {
          const response = await base.search.search(...args);
          return {
            groups: response.groups.map((g) => ({
              ...g,
              items: g.items.map((i) =>
                i.ref === 'T-226' ? { ...i, anchor: 'T-226#7f3a9c2b1e' } : i,
              ),
            })),
          };
        },
      },
    };
    const { user, box, router } = await openIn('/tasks', services);
    await user.type(box, 'kestrel');
    await screen.findByRole('group', { name: 'Tasks' });
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/tasks/T-226');
    });
    expect(router.state.location.hash).toBe('7f3a9c2b1e');
    await waitFor(async () => {
      expect((await services.api.listVisits()).items.map((i) => i.ref)).toEqual(['T-226']);
    });
  });

  it('@SHL-FR-13 the fixture search.task row component draws task results', async () => {
    const { user, box } = await openIn('/tasks');
    await user.type(box, 'kestrel');
    const row = await screen.findByTestId('task-search-row');
    expect(row).toHaveTextContent('T-226');
    expect(row).toHaveTextContent('todo');
  });

  it('@SHL-FR-13 the result count is announced politely', async () => {
    const { user, box } = await openIn('/tasks');
    await user.type(box, 'kestrel');
    const status = document.querySelector('[data-slot="command-status"]');
    await waitFor(
      () => {
        expect(status).toHaveTextContent(/^\d+ results?$/);
      },
      { timeout: 3000 },
    );
    expect(status).toHaveAttribute('aria-live', 'polite');
  });

  it('@SHL-FR-15 > limits the list to commands', async () => {
    const { user, box } = await openIn('/tasks');
    await user.type(box, '>');
    await screen.findByRole('group', { name: 'Commands' });
    expect(screen.queryByRole('group', { name: 'Go to' })).toBeNull();
    expect(options().map((o) => o.textContent)).toEqual(
      expect.arrayContaining([expect.stringContaining('Switch theme…')]),
    );
  });

  it('@SHL-FR-15 the theme sub-page applies Dark, and Backspace pops back to the parent item', async () => {
    const { user, box } = await openIn('/tasks');
    await user.type(box, '>theme');
    await waitFor(() => {
      expect(active(box)).toHaveTextContent('Switch theme…');
    });
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(box).toHaveAttribute('placeholder', 'Choose a theme…');
    });
    expect(box).toHaveFocus();
    expect(options().map((o) => o.textContent)).toEqual([
      expect.stringContaining('System'),
      expect.stringContaining('Light'),
      expect.stringContaining('Dark'),
    ]);
    // Backspace on the empty input goes back; the parent item is highlighted again.
    await user.keyboard('{Backspace}');
    await waitFor(() => {
      expect(box).toHaveValue('>theme');
    });
    expect(active(box)).toHaveTextContent('Switch theme…');
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(options()).toHaveLength(3);
    });
    await user.keyboard('{ArrowDown}{ArrowDown}{Enter}');
    await waitFor(() => {
      expect(document.documentElement.dataset['theme']).toBe('dark');
    });
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Command palette' })).toBeNull();
    });
  });

  it('@SHL-FR-15 the account menu shows the theme the palette chose', async () => {
    const { user, box } = await openIn('/tasks');
    await user.type(box, '>theme');
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(options()).toHaveLength(3);
    });
    await user.keyboard('{ArrowDown}{ArrowDown}{Enter}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Command palette' })).toBeNull();
    });
    await user.click(screen.getByRole('button', { name: /^Account menu/ }));
    expect(await screen.findByRole('menuitemradio', { name: 'Dark' })).toBeChecked();
  });

  it('@SHL-FR-15 the fixture "Assign to…" page lists 120 people through a virtualised list', async () => {
    const { user, box } = await openIn('/tasks');
    await user.type(box, '>assign');
    await waitFor(() => {
      expect(active(box)).toHaveTextContent('Assign to…');
    });
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(box).toHaveAttribute('placeholder', 'Assign to…');
    });
    await waitFor(() => {
      expect(options().length).toBeGreaterThan(5);
    });
    expect(options().length).toBeLessThan(60);
    expect(options()[0]).toHaveAttribute('aria-setsize', String(FIXTURE_ASSIGN_COUNT));
    await user.keyboard('{End}');
    await waitFor(() => {
      expect(active(box)).toHaveTextContent('Noor Tanaka');
    });
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(assigned).toEqual(['Noor Tanaka']);
    });
  });

  it('@SHL-FR-15 a rejecting command keeps the palette open and announces the error assertively', async () => {
    const { user, box } = await openIn('/tasks');
    await user.type(box, '>export');
    await waitFor(() => {
      expect(active(box)).toHaveTextContent('Export report');
    });
    await user.keyboard('{Enter}');
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('Export report: The export service is unavailable');
    expect(await dialog()).toBeVisible();
    // Still usable.
    await user.clear(box);
    await user.type(box, '>sett');
    await waitFor(() => {
      expect(active(box)).toHaveTextContent('Settings');
    });
    expect(screen.getByRole('alert')).toBeEmptyDOMElement();
  });

  it('@SHL-FR-15 a command offered only to admins (when) is absent for a member', async () => {
    const { user, box } = await openIn('/tasks', createFixtureServices({ role: 'member' }));
    await user.type(box, '>audit');
    await screen.findByRole('option', { name: /Search for/ });
    expect(screen.queryByRole('option', { name: /Open audit log/ })).toBeNull();
  });

  it('@SHL-FR-15 Search for "…" goes to /search with the query, also a numeric one', async () => {
    const { user, box, router } = await openIn('/tasks');
    await user.type(box, '>2026');
    await screen.findByRole('option', { name: /Search for "2026"/ });
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/search');
    });
    expect(router.state.location.search).toEqual({ q: '2026' });
  });

  it('@SHL-FR-15 Keyboard shortcuts from the palette opens the help sheet', async () => {
    const { user, box } = await openIn('/tasks');
    await user.type(box, '>keyboard');
    await waitFor(() => {
      expect(active(box)).toHaveTextContent('Keyboard shortcuts');
    });
    await user.keyboard('{Enter}');
    expect(await screen.findByRole('dialog', { name: 'Keyboard shortcuts' })).toBeVisible();
    expect(screen.queryByRole('dialog', { name: 'Command palette' })).toBeNull();
  });

  it('@SHL-FR-15 Turn single-key shortcuts off switches them off and persists it', async () => {
    const services = admin();
    const { user, box } = await openIn('/tasks', services);
    await user.type(box, '>single');
    await waitFor(() => {
      expect(active(box)).toHaveTextContent('Turn single-key shortcuts off');
    });
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(services.prefs.singleKeyShortcuts()).toBe(false);
    });
  });

  it('@SHL-FR-10 records the palette:open mark when the input has focus', async () => {
    await openIn('/tasks');
    expect(performance.getEntriesByName('palette:open').length).toBeGreaterThanOrEqual(1);
  });

  it('@SHL-FR-10 a second Ctrl K closes it', async () => {
    const { user } = await openIn('/tasks');
    await user.keyboard(chord);
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Command palette' })).toBeNull();
    });
  });
});
