import { Avatar, THEME_STORAGE_KEY } from '@wrapt/ui';
import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { PreferencesPatchBody } from '@wrapt/api-client/platform';
import { createStubApi } from '@/data/api';
import { defaultPreferences } from '@/mocks/state';
import { sessionStore } from '@/data/session';
import { RECENT_KEY } from '@/shell/prefs';
import { useHelpStore } from '@/shell/keyboard/help-store';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';
import { runAxe } from '@/test/axe';
import { setThemePreference } from '@/shell/theme-store';
import { resetDesktopBridge } from '@/boot/desktop';
import popupSource from './AccountMenuPopup.tsx?raw';

beforeEach(() => {
  localStorage.clear();
  document.documentElement.removeAttribute('data-theme');
  document.documentElement.style.colorScheme = '';
  useHelpStore.setState({ open: false });
  // The desktop app's answer is kept per page load; every test is a new page.
  resetDesktopBridge();
});

const trigger = () => screen.getByRole('button', { name: /^Account menu/ });

describe('account menu trigger', () => {
  it('keeps a coloured 26px avatar seeded by user id and its accessible name through popup handoff', async () => {
    const services = createFixtureServices();
    const reference = render(<Avatar name={services.user.name} seed={services.user.id} />);
    const hue = reference.container
      .querySelector<HTMLElement>('[data-avatar]')
      ?.style.getPropertyValue('--av-h');
    reference.unmount();
    await renderApp('/', { services });
    const assertAvatar = () => {
      expect(trigger()).toHaveAccessibleName('Account menu ML');
      const avatar = trigger().querySelector<HTMLElement>('[data-avatar]');
      expect(avatar).toHaveClass('size-[26px]', 'text-[10px]');
      expect(avatar).toHaveAttribute('title', 'Maya Lind');
      expect(avatar?.style.getPropertyValue('--av-h')).toBe(hue);
    };
    assertAvatar();
    await userEvent.click(trigger());
    await screen.findByRole('menuitem', { name: 'Profile' });
    assertAvatar();
  });
  it('has an accessible name, announces a menu before the first open, and shows the initials', async () => {
    await renderApp('/');
    expect(trigger()).toHaveAttribute('aria-haspopup', 'menu');
    expect(trigger()).toHaveAttribute('aria-expanded', 'false');
    expect(trigger().querySelector('[data-avatar]')).toHaveAttribute('data-initials', 'ML');
  });
});

describe('account menu items', () => {
  it('labels the first group with the user name and offers Profile and Settings', async () => {
    await renderApp('/');
    await userEvent.click(trigger());
    const group = await screen.findByRole('group', { name: 'Maya Lind' });
    expect(within(group).getByRole('menuitem', { name: 'Profile' })).toHaveAttribute(
      'href',
      '/settings',
    );
    expect(within(group).getByRole('menuitem', { name: 'Settings' })).toHaveAttribute(
      'href',
      '/settings',
    );
  });

  it('Settings navigates to /settings and closes the menu', async () => {
    const { router } = await renderApp('/');
    await userEvent.click(trigger());
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Settings' }));
    // `/settings` redirects to its first section.
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/settings/profile');
    });
    await waitFor(() => {
      expect(screen.queryByRole('menuitem', { name: 'Settings' })).toBeNull();
    });
  });

  it('Keyboard shortcuts shows the ? key and requests the help sheet', async () => {
    await renderApp('/');
    await userEvent.click(trigger());
    const item = await screen.findByRole('menuitem', { name: /Keyboard shortcuts/ });
    expect(within(item).getByText('?')).toBeInTheDocument();
    expect(useHelpStore.getState().open).toBe(false);
    await userEvent.click(item);
    expect(useHelpStore.getState().open).toBe(true);
  });

  describe('in the desktop app (OS3h-2)', () => {
    type Global = Window & { __TAURI__?: unknown };
    afterEach(() => {
      delete (window as Global).__TAURI__;
      resetDesktopBridge();
    });
    const desktop = (answer: Record<string, unknown>) => {
      const invoke = vi.fn((command: string) =>
        Promise.resolve(command === 'desktop_info' ? answer : null),
      );
      (window as Global).__TAURI__ = { core: { invoke } };
      return invoke;
    };

    it('offers Switch Wrapt… in the first group, which asks the app for its list', async () => {
      const invoke = desktop({ desktop: true, version: '0.2.0', switcher: true });
      await renderApp('/');
      await userEvent.click(trigger());
      const group = await screen.findByRole('group', { name: 'Maya Lind' });
      const item = await within(group).findByRole('menuitem', { name: 'Switch Wrapt…' });
      await userEvent.click(item);
      expect(invoke).toHaveBeenCalledWith('show_switcher');
      await waitFor(() => {
        expect(screen.queryByRole('menuitem', { name: 'Switch Wrapt…' })).toBeNull();
      });
    });

    it('offers nothing in a desktop app from before the switcher', async () => {
      const invoke = desktop({ desktop: true, version: '0.1.0' });
      await renderApp('/');
      await userEvent.click(trigger());
      await screen.findByRole('menuitem', { name: 'Settings' });
      await waitFor(() => {
        expect(invoke).toHaveBeenCalledWith('desktop_info');
      });
      expect(screen.queryByRole('menuitem', { name: 'Switch Wrapt…' })).toBeNull();
    });
  });

  it('offers no Switch Wrapt… in a browser', async () => {
    await renderApp('/');
    await userEvent.click(trigger());
    await screen.findByRole('menuitem', { name: 'Settings' });
    expect(screen.queryByRole('menuitem', { name: 'Switch Wrapt…' })).toBeNull();
  });

  it('shows Admin to an admin only', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    await userEvent.click(trigger());
    expect(await screen.findByRole('menuitem', { name: 'Admin' })).toHaveAttribute(
      'href',
      '/admin',
    );
  });

  it.each(['member', 'guest'] as const)('hides Admin from a %s', async (role) => {
    await renderApp('/', { services: createFixtureServices({ role }) });
    await userEvent.click(trigger());
    await screen.findByRole('menuitem', { name: 'Settings' });
    expect(screen.queryByRole('menuitem', { name: 'Admin' })).toBeNull();
  });

  it('shows the bootstrap user: the name in the group label and the initials', async () => {
    const services = createFixtureServices({ role: 'member' });
    services.user.name = 'Tom Becker';
    await renderApp('/', { services });
    expect(trigger().querySelector('[data-avatar]')).toHaveAttribute('data-initials', 'TB');
    await userEvent.click(trigger());
    expect(await screen.findByRole('group', { name: 'Tom Becker' })).toBeInTheDocument();
  });

  it('Sign out is enabled: it clears client state and submits a POST form to /auth/logout with the csrf field', async () => {
    sessionStore.getState().setSession({ csrfToken: 'csrf-menu', userId: 'u1', role: 'member' });
    localStorage.setItem(RECENT_KEY, '{"user":"u1","refs":["T-1"]}');
    const submit = vi
      .spyOn(HTMLFormElement.prototype, 'submit')
      .mockImplementation(() => undefined);
    try {
      await renderApp('/');
      await userEvent.click(trigger());
      const signOutItem = await screen.findByRole('menuitem', { name: 'Sign out' });
      expect(signOutItem).not.toHaveAttribute('aria-disabled', 'true');
      await userEvent.click(signOutItem);
      await waitFor(() => {
        expect(submit).toHaveBeenCalledOnce();
      });
      const form = document.querySelector<HTMLFormElement>('form[action="/auth/logout"]');
      expect(form?.method).toBe('post');
      expect(form?.querySelector<HTMLInputElement>('input[name="csrf"]')?.value).toBe('csrf-menu');
      expect(localStorage.getItem(RECENT_KEY)).toBeNull();
      expect(sessionStore.getState().csrfToken).toBeUndefined();
    } finally {
      submit.mockRestore();
      document.querySelector('form[action="/auth/logout"]')?.remove();
    }
  });

  it('has no axe violations while open', async () => {
    await renderApp('/');
    await userEvent.click(trigger());
    await screen.findByRole('menuitem', { name: 'Settings' });
    expect(await runAxe(document.body)).toEqual([]);
  });
});

describe('theme in the account menu', () => {
  it('offers System, Light and Dark as a radio group', async () => {
    await renderApp('/');
    await userEvent.click(trigger());
    expect(await screen.findByRole('menuitemradio', { name: 'System' })).toBeInTheDocument();
    expect(screen.getByRole('menuitemradio', { name: 'Light' })).toBeInTheDocument();
    expect(screen.getByRole('menuitemradio', { name: 'Dark' })).toBeInTheDocument();
    expect(screen.getByRole('menuitemradio', { name: 'System' })).toBeChecked();
    expect(screen.getByRole('group', { name: 'Theme' })).toBeInTheDocument();
  });

  it('applies and stores Dark, then removes both for System', async () => {
    await renderApp('/');
    await userEvent.click(trigger());
    await userEvent.click(await screen.findByRole('menuitemradio', { name: 'Dark' }));
    expect(document.documentElement.getAttribute('data-theme')).toBe('dark');
    expect(document.documentElement.style.colorScheme).toBe('dark');
    expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe('dark');
    expect(screen.getByRole('menuitemradio', { name: 'Dark' })).toBeChecked();

    await userEvent.click(screen.getByRole('menuitemradio', { name: 'System' }));
    expect(document.documentElement.hasAttribute('data-theme')).toBe(false);
    expect(document.documentElement.style.colorScheme).toBe('');
    expect(localStorage.getItem(THEME_STORAGE_KEY)).toBeNull();
  });

  it('saves the choice to the account after applying it', async () => {
    const savePreferences = vi.fn((body: PreferencesPatchBody) =>
      Promise.resolve(defaultPreferences({ theme: body.theme ?? 'system' })),
    );
    const services = createFixtureServices({ api: createStubApi({ savePreferences }) });
    await renderApp('/', { services });
    await userEvent.click(trigger());
    await userEvent.click(await screen.findByRole('menuitemradio', { name: 'Dark' }));
    expect(document.documentElement.getAttribute('data-theme')).toBe('dark');
    await waitFor(() => {
      expect(savePreferences).toHaveBeenCalledWith({ theme: 'dark' }, expect.any(Object));
    });
  });

  it('follows a change made elsewhere (the palette) while the menu stays mounted', async () => {
    const user = userEvent.setup();
    await renderApp('/');
    await user.click(trigger());
    expect(await screen.findByRole('menuitemradio', { name: 'System' })).toBeChecked();
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('menu')).toBeNull();
    });
    act(() => {
      setThemePreference('dark');
    });
    await user.click(trigger());
    expect(await screen.findByRole('menuitemradio', { name: 'Dark' })).toBeChecked();
    expect(screen.getByRole('menuitemradio', { name: 'System' })).not.toBeChecked();
  });

  it('starts from the stored preference', async () => {
    localStorage.setItem(THEME_STORAGE_KEY, 'light');
    await renderApp('/');
    await userEvent.click(trigger());
    expect(await screen.findByRole('menuitemradio', { name: 'Light' })).toBeChecked();
  });
});

describe('account menu focus', () => {
  it('first keyboard open focuses the first item, Escape returns focus to the trigger, and so does the second open', async () => {
    const user = userEvent.setup();
    await renderApp('/');
    trigger().focus();
    await user.keyboard('{Enter}');
    const profile = await screen.findByRole('menuitem', { name: 'Profile' });
    await waitFor(() => {
      expect(document.activeElement).toBe(profile);
    });
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('menuitem', { name: 'Profile' })).toBeNull();
    });
    expect(trigger()).toHaveFocus();

    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(document.activeElement?.getAttribute('role')).toMatch(/^menuitem/);
    });
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(trigger()).toHaveFocus();
    });
  });

  it('first click open, choosing Dark and closing returns focus to the trigger; the second open does too', async () => {
    const user = userEvent.setup();
    await renderApp('/');
    await user.click(trigger());
    await user.click(await screen.findByRole('menuitemradio', { name: 'Dark' }));
    expect(document.documentElement.getAttribute('data-theme')).toBe('dark');
    // Radio items keep the menu open (the checked state stays visible); closing returns focus.
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(trigger()).toHaveFocus();
    });

    await user.click(trigger());
    await user.click(await screen.findByRole('menuitemradio', { name: 'Light' }));
    expect(document.documentElement.getAttribute('data-theme')).toBe('light');
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(trigger()).toHaveFocus();
    });
  });
});

describe('account menu popup', () => {
  it('uses only public Base UI props (no initialFocus, which Menu.Popup does not document)', () => {
    expect(popupSource).not.toContain('initialFocus');
  });
});
