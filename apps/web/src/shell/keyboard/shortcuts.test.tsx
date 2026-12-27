import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { StrictMode } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { NAV, type NavConfig } from '@/shell/nav.config';
import { usePaletteStore } from '@/shell/palette/store';
import { ShellServicesContext } from '@/shell/services';
import { createFixtureServices } from '@/test/fixtures/services';
import { fixtureModulesCrmFlagged } from '@/test/fixtures/modules';
import { runAxe } from '@/test/axe';
import { renderApp } from '@/test/render-app';
import { useHelpStore } from './help-store';
import { HelpSheetHost } from './ShortcutHost';
import { ShortcutProvider } from './ShortcutProvider';
import { useShortcut, useShortcutRuntime, useShortcutScope, useShortcutState } from './hooks';
import { SEQUENCE_WINDOW_MS } from './registry';

beforeEach(() => {
  localStorage.clear();
  usePaletteStore.setState({ open: false });
  useHelpStore.setState({ open: false });
});

/** Loops placed under Threads by an override (the generic tab placement). */
const AS_TAB: NavConfig = {
  ...NAV,
  overrides: { ...NAV.overrides, loops: { placement: 'tab', parent: 'threads', order: 20 } },
};

/** US layout: key and code agree. */
function key(k: string, init: KeyboardEventInit = {}, target: Element = document.body) {
  const code = /^[a-z]$/i.test(k) ? `Key${k.toUpperCase()}` : '';
  fireEvent.keyDown(target, { key: k, code, ...init });
}
const keys = (...ks: string[]) => {
  for (const k of ks) key(k);
};

describe('hooks', () => {
  function Wrapt({ children }: { children: React.ReactNode }) {
    return (
      <ShellServicesContext value={createFixtureServices()}>
        <ShortcutProvider>{children}</ShortcutProvider>
      </ShellServicesContext>
    );
  }

  it('useShortcut registers with the component and unregisters when it unmounts', () => {
    const run = vi.fn();
    function Bound() {
      useShortcut({ id: 't.x', keys: 'x', scope: 'global', group: 'T', label: 'X', run });
      return null;
    }
    const { rerender } = render(
      <Wrapt>
        <Bound />
      </Wrapt>,
    );
    key('x');
    expect(run).toHaveBeenCalledTimes(1);
    rerender(<Wrapt>{null}</Wrapt>);
    key('x');
    expect(run).toHaveBeenCalledTimes(1);
  });

  it('StrictMode leaves exactly one registration and one scope, removed on unmount', () => {
    const run = vi.fn();
    let registry: ReturnType<typeof useShortcutRuntime>['registry'] | undefined;
    function Bound() {
      registry = useShortcutRuntime().registry;
      useShortcut({ id: 't.s', keys: 'x', scope: 'global', group: 'T', label: 'S', run });
      useShortcutScope('overlay:strict');
      return null;
    }
    const { rerender } = render(
      <StrictMode>
        <Wrapt>
          <Bound />
        </Wrapt>
      </StrictMode>,
    );
    expect(registry?.bindings().filter((b) => b.id === 't.s')).toHaveLength(1);
    expect(registry?.activeScopes()).toEqual(['overlay:strict']);
    rerender(
      <StrictMode>
        <Wrapt>{null}</Wrapt>
      </StrictMode>,
    );
    expect(registry?.bindings().filter((b) => b.id === 't.s')).toHaveLength(0);
    expect(registry?.activeScopes()).toEqual([]);
  });

  it('useShortcut uses the latest `run` without re-registering', () => {
    const calls: string[] = [];
    function Bound({ name }: { name: string }) {
      useShortcut({
        id: 't.x',
        keys: 'x',
        scope: 'global',
        group: 'T',
        label: 'X',
        run: () => calls.push(name),
      });
      return null;
    }
    const { rerender } = render(
      <Wrapt>
        <Bound name="one" />
      </Wrapt>,
    );
    rerender(
      <Wrapt>
        <Bound name="two" />
      </Wrapt>,
    );
    key('x');
    expect(calls).toEqual(['two']);
  });

  it('useShortcutScope stacks and pops with the component', () => {
    const route = vi.fn();
    const list = vi.fn();
    function Route({ children }: { children?: React.ReactNode }) {
      useShortcutScope('route:r');
      useShortcut({
        id: 't.route',
        keys: 'x',
        scope: 'route:r',
        group: 'T',
        label: 'R',
        run: route,
      });
      return <>{children}</>;
    }
    function List() {
      useShortcutScope('list:l');
      useShortcut({ id: 't.list', keys: 'x', scope: 'list:l', group: 'T', label: 'L', run: list });
      return null;
    }
    const { rerender } = render(
      <Wrapt>
        <Route>
          <List />
        </Route>
      </Wrapt>,
    );
    key('x');
    expect([route.mock.calls.length, list.mock.calls.length]).toEqual([0, 1]);
    rerender(
      <Wrapt>
        <Route />
      </Wrapt>,
    );
    key('x');
    expect([route.mock.calls.length, list.mock.calls.length]).toEqual([1, 1]);
    rerender(<Wrapt>{null}</Wrapt>);
    key('x');
    expect([route.mock.calls.length, list.mock.calls.length]).toEqual([1, 1]);
  });

  it('throws outside a provider', () => {
    const spy = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    function Bound() {
      useShortcutState((s) => s.bindings);
      return null;
    }
    expect(() => render(<Bound />)).toThrow(/ShortcutProvider/);
    spy.mockRestore();
  });

  it('listens once on the document, in the bubble phase', () => {
    const add = vi.spyOn(document, 'addEventListener');
    render(<Wrapt>{null}</Wrapt>);
    const calls = add.mock.calls.filter(([type]) => type === 'keydown');
    expect(calls).toHaveLength(1);
    const options = calls[0]?.[2];
    expect(
      options === undefined ||
        options === false ||
        (options as AddEventListenerOptions).capture !== true,
    ).toBe(true);
    add.mockRestore();
  });
});

describe('global bindings', () => {
  const admin = () => createFixtureServices({ role: 'admin' });

  it('g i goes to the Inbox, g h to Home', async () => {
    const { router } = await renderApp('/tasks', { services: admin() });
    keys('g', 'i');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/inbox');
    });
    keys('g', 'h');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/');
    });
  });

  it('g i works on a Cyrillic layout, where event.key is not Latin', async () => {
    const { router } = await renderApp('/tasks', { services: admin() });
    fireEvent.keyDown(document.body, { key: 'п', code: 'KeyG' });
    fireEvent.keyDown(document.body, { key: 'ш', code: 'KeyI' });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/inbox');
    });
  });

  it('g l goes to /loops with the default NAV, where Loops is a top-level item', async () => {
    const { router } = await renderApp('/', { services: admin() });
    keys('g', 'l');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/loops');
    });
  });

  it('g l still goes to /loops when an override places Loops as a tab under Threads', async () => {
    const { router } = await renderApp('/', {
      services: createFixtureServices({ role: 'admin', nav: AS_TAB }),
    });
    keys('g', 'l');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/loops');
    });
  });

  it.each([
    ['t', '/tasks'],
    ['m', '/meetings'],
    ['r', '/threads'],
    ['n', '/notes'],
    ['w', '/web'],
    ['p', '/product'],
    ['v', '/revenue'],
    ['a', '/ab'],
    ['c', '/crm'],
  ])('g %s goes to %s', async (letter, path) => {
    const { router } = await renderApp('/inbox', { services: admin() });
    keys('g', letter);
    await waitFor(() => {
      expect(router.state.location.pathname).toBe(path);
    });
  });

  it('g y goes to My tasks (/tasks?owner=me)', async () => {
    const { router } = await renderApp('/inbox', { services: admin() });
    keys('g', 'y');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/tasks');
    });
    expect(router.state.location.search).toEqual({ owner: 'me' });
  });

  it('g c is unbound for a guest, and for a member while CRM is behind an unset feature flag', async () => {
    const guest = await renderApp('/inbox', { services: createFixtureServices({ role: 'guest' }) });
    keys('g', 'c');
    expect(guest.router.state.location.pathname).toBe('/inbox');
    expect(
      guest.services.registry.visibleModules({ role: 'guest' }).some((m) => m.id === 'crm'),
    ).toBe(false);
    cleanup();

    const flagged = await renderApp('/inbox', {
      services: createFixtureServices({ role: 'member', modules: fixtureModulesCrmFlagged }),
    });
    keys('g', 'c');
    expect(flagged.router.state.location.pathname).toBe('/inbox');
  });

  it('g c works once the CRM feature is on for a member', async () => {
    const { router } = await renderApp('/inbox', {
      services: createFixtureServices({
        role: 'member',
        modules: fixtureModulesCrmFlagged,
        features: ['module.crm'],
      }),
    });
    keys('g', 'c');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/crm');
    });
  });

  it('mod+k toggles the palette, also from a text field; ? in a text field does not open help', async () => {
    await renderApp('/', { services: admin() });
    key('k', { ctrlKey: true });
    expect(usePaletteStore.getState().open).toBe(true);
    const input = document.createElement('input');
    document.body.append(input);
    input.focus();
    key('k', { ctrlKey: true }, input);
    expect(usePaletteStore.getState().open).toBe(false);
    key('?', { shiftKey: true }, input);
    expect(useHelpStore.getState().open).toBe(false);
  });

  it('g then mod+k opens the palette with one press', async () => {
    await renderApp('/', { services: admin() });
    key('g');
    key('k', { ctrlKey: true });
    expect(usePaletteStore.getState().open).toBe(true);
  });

  it('the open account menu is an overlay: g i and ? do nothing, mod+k still works', async () => {
    const user = userEvent.setup();
    const { router } = await renderApp('/tasks', { services: admin() });
    await user.click(screen.getByRole('button', { name: /^Account menu/ }));
    await screen.findByRole('menu');
    keys('g', 'i');
    key('?', { shiftKey: true });
    expect(router.state.location.pathname).toBe('/tasks');
    expect(useHelpStore.getState().open).toBe(false);
    key('k', { ctrlKey: true });
    expect(usePaletteStore.getState().open).toBe(true);
    key('k', { ctrlKey: true });
    // Closed, the sequence works again.
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('menu')).toBeNull();
    });
    keys('g', 'i');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/inbox');
    });
  });

  it('uses Meta for mod on a Mac', async () => {
    await renderApp('/', { services: createFixtureServices({ platform: 'mac' }) });
    key('k', { ctrlKey: true });
    expect(usePaletteStore.getState().open).toBe(false);
    key('k', { metaKey: true });
    expect(usePaletteStore.getState().open).toBe(true);
  });
});

describe('the sequence hint', () => {
  it('shows "G…" in a status region after g, and clears after the window', async () => {
    await renderApp('/', { services: createFixtureServices() });
    const hint = screen.getByRole('status', { name: 'Shortcut sequence' });
    expect(hint).toBeEmptyDOMElement();
    key('g');
    expect(hint).toHaveTextContent('G…');
    await waitFor(
      () => {
        expect(hint).toBeEmptyDOMElement();
      },
      { timeout: SEQUENCE_WINDOW_MS + 700 },
    );
  });

  it('clears when the sequence completes', async () => {
    await renderApp('/', { services: createFixtureServices() });
    const hint = screen.getByRole('status', { name: 'Shortcut sequence' });
    keys('g');
    expect(hint).toHaveTextContent('G…');
    keys('i');
    expect(hint).toBeEmptyDOMElement();
  });
});

describe('the help sheet', () => {
  it('? opens it, listing registered bindings by group with their keys', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    key('?', { shiftKey: true });
    const dialog = await screen.findByRole('dialog', { name: 'Keyboard shortcuts' });
    const goTo = within(dialog).getByRole('region', { name: 'Go to' });
    const inbox = within(goTo).getByText('Go to Inbox').closest('li');
    expect(inbox).not.toBeNull();
    expect(within(inbox as HTMLElement).getAllByText(/^[GI]$/)).toHaveLength(2);
    expect(within(goTo).getByText('Go to My tasks')).toBeInTheDocument();
    const general = within(dialog).getByRole('region', { name: 'General' });
    expect(within(general).getByText('Open the command palette')).toBeInTheDocument();
    expect(within(general).getByText('Ctrl K')).toBeInTheDocument();
    expect(within(general).getByText('Show keyboard shortcuts')).toBeInTheDocument();
  });

  it('lists no module the viewer cannot see', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'guest' }) });
    key('?', { shiftKey: true });
    const dialog = await screen.findByRole('dialog', { name: 'Keyboard shortcuts' });
    expect(within(dialog).queryByText('Go to CRM')).toBeNull();
    expect(within(dialog).getByText('Go to Tasks')).toBeInTheDocument();
  });

  it('opens from the help store (the account menu calls openHelp)', async () => {
    await renderApp('/', { services: createFixtureServices() });
    act(() => {
      useHelpStore.getState().openHelp();
    });
    expect(await screen.findByRole('dialog', { name: 'Keyboard shortcuts' })).toBeInTheDocument();
  });

  it('has no axe violations when open', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    key('?', { shiftKey: true });
    await screen.findByRole('dialog', { name: 'Keyboard shortcuts' });
    expect(await runAxe(document.body)).toEqual([]);
  });

  it('the switch turns single keys off, keeps mod+k, and persists across a reload', async () => {
    const first = await renderApp('/tasks', { services: createFixtureServices({ role: 'admin' }) });
    key('?', { shiftKey: true });
    const dialog = await screen.findByRole('dialog', { name: 'Keyboard shortcuts' });
    const toggle = within(dialog).getByRole('switch', { name: 'Single-key shortcuts' });
    expect(toggle).toHaveAttribute('aria-checked', 'true');
    fireEvent.click(toggle);
    await waitFor(() => {
      expect(toggle).toHaveAttribute('aria-checked', 'false');
    });
    expect(localStorage.getItem('wrapt.shortcuts.single-key')).toBe('off');

    // Close, then the sequence no longer works but mod+k does.
    key('Escape');
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    keys('g', 'i');
    expect(first.router.state.location.pathname).toBe('/tasks');
    key('k', { ctrlKey: true });
    expect(usePaletteStore.getState().open).toBe(true);
    cleanup();
    usePaletteStore.setState({ open: false });

    // A reload is a new render reading the same LocalPrefs storage.
    const second = await renderApp('/tasks', {
      services: createFixtureServices({ role: 'admin' }),
    });
    keys('g', 'i');
    expect(second.router.state.location.pathname).toBe('/tasks');
    key('?', { shiftKey: true });
    expect(useHelpStore.getState().open).toBe(false);
    act(() => {
      useHelpStore.getState().openHelp();
    });
    const again = await screen.findByRole('dialog', { name: 'Keyboard shortcuts' });
    expect(within(again).getByRole('switch', { name: 'Single-key shortcuts' })).toHaveAttribute(
      'aria-checked',
      'false',
    );
  });

  it('Esc in an open overlay closes only that overlay and fires no lower-scope esc binding', async () => {
    const lower = vi.fn();
    function Lower() {
      useShortcutScope('route:probe');
      useShortcut({
        id: 'probe.esc',
        keys: 'esc',
        scope: 'route:probe',
        group: 'T',
        label: 'P',
        run: lower,
      });
      return null;
    }
    render(
      <ShellServicesContext value={createFixtureServices()}>
        <ShortcutProvider>
          <Lower />
          <HelpSheetHost />
        </ShortcutProvider>
      </ShellServicesContext>,
    );
    // With no overlay the lower binding fires.
    key('Escape');
    expect(lower).toHaveBeenCalledTimes(1);

    act(() => {
      useHelpStore.getState().openHelp();
    });
    await screen.findByRole('dialog', { name: 'Keyboard shortcuts' });
    key('Escape');
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(useHelpStore.getState().open).toBe(false);
    expect(lower).toHaveBeenCalledTimes(1);

    // The overlay scope is gone with the dialog: the lower binding works again.
    key('Escape');
    expect(lower).toHaveBeenCalledTimes(2);
  });
});
