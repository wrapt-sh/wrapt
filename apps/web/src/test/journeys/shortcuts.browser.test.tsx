import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it } from 'vitest';
import { useHelpStore } from '@/shell/keyboard/help-store';
import { usePaletteStore } from '@/shell/palette/store';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';

beforeEach(() => {
  localStorage.clear();
  usePaletteStore.setState({ open: false });
  useHelpStore.setState({ open: false });
});

const admin = () => createFixtureServices({ role: 'admin' });

describe('shortcuts in Chromium', () => {
  it('@SHL-FR-10 g i with real key events goes to the Inbox, g then a wrong key does not', async () => {
    const user = userEvent.setup();
    const { router } = await renderApp('/tasks', { services: admin() });
    await user.keyboard('gx');
    await user.keyboard('i');
    expect(router.state.location.pathname).toBe('/tasks');
    await user.keyboard('gi');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/inbox');
    });
  });

  it('@SHL-FR-10 g i works on a Cyrillic layout (event.key is not Latin)', async () => {
    const { router } = await renderApp('/tasks', { services: admin() });
    for (const [key, code] of [
      ['п', 'KeyG'],
      ['ш', 'KeyI'],
    ] as const) {
      document.body.dispatchEvent(new KeyboardEvent('keydown', { key, code, bubbles: true }));
    }
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/inbox');
    });
  });

  it('@SHL-FR-10 ? opens the help sheet; the switch persists across a reload', async () => {
    const user = userEvent.setup();
    const { router } = await renderApp('/tasks', { services: admin() });
    await user.keyboard('?');
    const dialog = await screen.findByRole('dialog', { name: 'Keyboard shortcuts' });
    await user.click(within(dialog).getByRole('switch', { name: 'Single-key shortcuts' }));
    expect(localStorage.getItem('wrapt.shortcuts.single-key')).toBe('off');
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    await user.keyboard('gi');
    expect(router.state.location.pathname).toBe('/tasks');

    cleanup();
    const reloaded = await renderApp('/tasks', { services: admin() });
    await user.keyboard('gi');
    expect(reloaded.router.state.location.pathname).toBe('/tasks');
    await user.keyboard('{Control>}k{/Control}');
    expect(usePaletteStore.getState().open).toBe(true);
  });

  it('@SHL-FR-10 the "G…" hint shows while a sequence waits and goes away', async () => {
    const user = userEvent.setup();
    await renderApp('/', { services: admin() });
    const hint = screen.getByRole('status', { name: 'Shortcut sequence' });
    await user.keyboard('g');
    expect(hint).toHaveTextContent('G…');
    await waitFor(
      () => {
        expect(hint).toBeEmptyDOMElement();
      },
      { timeout: 2000 },
    );
  });
});
