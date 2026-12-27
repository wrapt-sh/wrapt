import { THEME_STORAGE_KEY } from '@wrapt/ui';
import { createMemoryHistory } from '@tanstack/react-router';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { boot, type BootHandle } from '@/boot/boot';
import { createFakeLocation, type LocationAdapter } from '@/boot/location';
import { sessionStore } from '@/data/session';
import { defaultPreferences, mockState, resetMockState } from '@/mocks/state';
import { statusStore } from '@/shell/system/status-store';
import { createVersionStore } from '@/shell/system/version-store';

/**
 * Journeys 1 and 2 of plan 4.9, against the real MSW service worker in Chromium. Mock mode is
 * switched on with `MODE=mock`; navigations go through the injected location adapter, and the test
 * follows them by booting again at the target URL (what a document navigation does).
 */

let handle: BootHandle | undefined;
let container: HTMLElement;

type Fake = ReturnType<typeof createFakeLocation>;

async function bootAt(url: string): Promise<{ location: Fake; handle: BootHandle }> {
  handle?.unmount();
  const location = createFakeLocation(url);
  handle = await boot({
    container,
    location,
    history: createMemoryHistory({ initialEntries: [url] }),
    version: createVersionStore('2026.10.23'),
  });
  return { location, handle };
}

/** Boots again at the URL the last navigation went to. */
async function follow(location: LocationAdapter & Pick<Fake, 'navigations'>): Promise<Fake> {
  const last = location.navigations.at(-1);
  if (!last) throw new Error('no navigation to follow');
  return (await bootAt(last.url)).location;
}

/** Fills the mock login form (Email and Password) and submits it, as a person does. */
async function signInThroughForm(
  user: ReturnType<typeof userEvent.setup>,
  email: string,
): Promise<void> {
  await user.type(screen.getByLabelText('Email'), email);
  await user.type(screen.getByLabelText('Password'), 'mock-password-example');
  await user.click(screen.getByRole('button', { name: 'Sign in' }));
}

beforeAll(() => {
  vi.stubEnv('MODE', 'mock');
});

afterAll(() => {
  vi.unstubAllEnvs();
});

beforeEach(() => {
  sessionStorage.clear();
  localStorage.clear();
  resetMockState();
  document.documentElement.removeAttribute('data-theme');
  container = document.createElement('div');
  document.body.append(container);
});
afterEach(() => {
  handle?.unmount();
  handle = undefined;
  container.remove();
  sessionStorage.clear();
  sessionStore.getState().reset();
  statusStore.getState().setEnvironment(undefined);
});

describe('boot, 401 and mock sign-in (plan journey 1)', () => {
  it('@ADR-0021 a 401 redirects to sign-in; signing in as Maya returns to the path; sign-out lands on sign-in', async () => {
    const user = userEvent.setup();
    // Boot with no session: bootstrap answers 401 (problem+json) and the app goes to sign-in.
    const first = await bootAt('/settings/sessions?tab=a#row');
    expect(first.location.navigations).toEqual([
      {
        kind: 'replace',
        url: `/auth/login?return=${encodeURIComponent('/settings/sessions?tab=a#row')}`,
      },
    ]);
    expect(container).toBeEmptyDOMElement();

    // The document navigation to /auth/login renders the mock sign-in page.
    const login = await follow(first.location);
    expect(login.pathname).toBe('/auth/login');
    expect(await screen.findByRole('heading', { name: 'Sign in to Wrapt' })).toBeVisible();
    expect(screen.getByLabelText('Email')).toBeVisible();

    // Sign in as Maya with the form: back at the original path, bootstrap succeeds.
    await signInThroughForm(user, 'maya@wrapt.example');
    await waitFor(() => {
      expect(login.navigations).toHaveLength(1);
    });
    expect(login.navigations[0]).toEqual({ kind: 'assign', url: '/settings/sessions?tab=a#row' });
    const back = await follow(login);
    expect(back.pathname).toBe('/settings/sessions');
    const trigger = await screen.findByRole('button', { name: 'Account menu ML' });
    expect(sessionStore.getState()).toMatchObject({ role: 'admin' });
    expect(sessionStore.getState().csrfToken).toMatch(/^mock-csrf-/);

    // Sign out through the account menu: back to the sign-in page.
    await user.click(trigger);
    await user.click(await screen.findByRole('menuitem', { name: 'Sign out' }));
    await waitFor(() => {
      expect(back.navigations).toHaveLength(1);
    });
    expect(back.navigations[0]).toEqual({ kind: 'assign', url: '/auth/login' });
    expect(sessionStorage.getItem('wrapt.mock.session')).toBeNull();
    expect(sessionStore.getState().csrfToken).toBeUndefined();
    await follow(back);
    expect(await screen.findByRole('heading', { name: 'Sign in to Wrapt' })).toBeVisible();
    // The session is gone: booting at an app path goes to sign-in again.
    const again = await bootAt('/');
    expect(again.location.navigations[0]?.url).toBe(
      `/auth/login?return=${encodeURIComponent('/')}`,
    );
  });
});

describe('bootstrap success (plan journey 2)', () => {
  it('@SHL-FR-05 shows the bootstrap user, the environment in the logo and applies the bootstrap theme', async () => {
    mockState.preferences = defaultPreferences({ theme: 'dark', version: 2 });
    localStorage.setItem(THEME_STORAGE_KEY, 'light');
    const user = userEvent.setup();
    const login = await bootAt('/auth/login?return=%2F');
    await screen.findByLabelText('Email');
    await signInThroughForm(user, 'tom@wrapt.example');
    await waitFor(() => {
      expect(login.location.navigations).toHaveLength(1);
    });
    const { location } = await bootAt('/');
    await screen.findByRole('button', { name: 'Account menu TB' });
    expect(location.navigations).toEqual([]);
    // No environment banner; the logo shows the environment instead.
    expect(
      screen.queryByText(/Sample data: people, companies and numbers are invented/),
    ).toBeNull();
    expect(screen.getByRole('link', { name: 'Dev (Wrapt)' })).toBeVisible();
    // The server's theme won over the stored one and was written back.
    expect(document.documentElement.getAttribute('data-theme')).toBe('dark');
    expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe('dark');
    // Tom is a member: no Admin item.
    await user.click(screen.getByRole('button', { name: 'Account menu TB' }));
    await screen.findByRole('menuitem', { name: 'Settings' });
    expect(screen.queryByRole('menuitem', { name: 'Admin' })).toBeNull();
  });
});
