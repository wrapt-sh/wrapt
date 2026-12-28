import { createMemoryHistory } from '@tanstack/react-router';
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { boot, type BootHandle } from '@/boot/boot';
import { createFakeLocation } from '@/boot/location';
import { createPersistenceStep } from '@/data/persistence-step';
import { sessionStore } from '@/data/session';
import { MOCK_USERS } from '@/mocks/fixtures';
import { worker } from '@/mocks/browser';
import { defaultPreferences, mockState, resetMockState, startMockSession } from '@/mocks/state';
import { statusStore } from '@/shell/system/status-store';
import { createVersionStore } from '@/shell/system/version-store';

/**
 * Journeys 3 and 9 of plan 4.9 against the real MSW service worker in Chromium: CSRF on writes
 * (SHL-FR-84, SHL-FR-83, ADR-0009) and offline as read-only (ADR-0021 section 4, plan D20).
 * The app boots in `mock` mode signed in as Maya (admin); the browser's own `offline` and `online`
 * events drive the offline state, as the real ones do.
 */

const maya = MOCK_USERS[0]?.user.id ?? '';

interface Sent {
  method: string;
  url: string;
  csrf: string | null;
  idempotencyKey: string | null;
}
const sent: Sent[] = [];
const onRequest = ({ request }: { request: Request }) => {
  sent.push({
    method: request.method,
    url: new URL(request.url).pathname,
    csrf: request.headers.get('X-CSRF-Token'),
    idempotencyKey: request.headers.get('Idempotency-Key'),
  });
};
const writes = () => sent.filter((r) => r.method !== 'GET');

function memoryStore() {
  const map = new Map<string, unknown>();
  return {
    get: (key: string) => Promise.resolve(map.get(key)),
    set: (key: string, value: unknown) => {
      map.set(key, value);
      return Promise.resolve();
    },
    del: (key: string) => {
      map.delete(key);
      return Promise.resolve();
    },
  };
}

let handle: BootHandle | undefined;
let container: HTMLElement;
let csrf = '';

async function bootAt(url: string): Promise<void> {
  handle = await boot({
    container,
    location: createFakeLocation(`${window.location.origin}${url}`),
    history: createMemoryHistory({ initialEntries: [url] }),
    version: createVersionStore('2026.10.23'),
    // The data layer (the shared query function) is installed by this step; the cache is kept in memory.
    persistence: createPersistenceStep({ store: memoryStore() }),
  });
  if (!handle.app) throw new Error('the app did not boot');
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
  csrf = startMockSession(maya).csrfToken;
  sent.length = 0;
  container = document.createElement('div');
  document.body.append(container);
  worker.events.on('request:start', onRequest);
});
afterEach(() => {
  worker.events.removeListener('request:start', onRequest);
  act(() => {
    window.dispatchEvent(new Event('online'));
  });
  handle?.unmount();
  handle = undefined;
  container.remove();
  sessionStorage.clear();
  sessionStore.getState().reset();
  statusStore.getState().setEnvironment(undefined);
  document.documentElement.removeAttribute('data-theme');
});

describe('the Admin menu with the real modules (threads-ux-v2 D11)', () => {
  it('@SHL-FR-95 groups the sections: Threads, Skills, Account pool, Runners and Loops under Agents, the plugins under Plugins', async () => {
    const user = userEvent.setup();
    await bootAt('/admin');
    const nav = await screen.findByRole('navigation', { name: 'Admin sections' });
    const labels = () =>
      within(nav)
        .getAllByRole('link')
        .map((a) => a.textContent);
    await waitFor(() => {
      expect(labels()).toContain('Loops');
    });
    await waitFor(() => {
      expect(labels()).toContain('Users');
    });
    expect(labels()).toEqual([
      'Projects',
      'Users',
      'Sign-in',
      'Grants',
      'Integrations',
      'Email delivery',
      'Onboarding',
      'Threads',
      'Skills',
      'Account pool',
      'Runners',
      'Loops',
      'Manage plugins',
      'Campaigns',
      'CRM',
      'Web analytics',
      'Product analytics',
      'Instance',
      'System',
      'Audit',
    ]);
    expect(
      within(nav)
        .getAllByRole('list')
        .map((list) => list.getAttribute('aria-labelledby'))
        .map((id) => document.getElementById(id ?? '')?.textContent),
    ).toEqual(['Workspace', 'Agents', 'Plugins', 'System']);

    // The pool lives here; the old Threads path hands over to it.
    await user.click(within(nav).getByRole('link', { name: 'Account pool' }));
    expect(await screen.findByRole('heading', { level: 2, name: 'Account pool' })).toBeVisible();
  });

  it('@SHL-FR-95 /threads/pool redirects to Admin > Account pool', async () => {
    await bootAt('/threads/pool');
    expect(await screen.findByRole('heading', { level: 2, name: 'Account pool' })).toBeVisible();
    const nav = await screen.findByRole('navigation', { name: 'Admin sections' });
    expect(within(nav).getByRole('link', { name: 'Account pool' })).toHaveAttribute(
      'aria-current',
      'page',
    );
  });
});

describe('CSRF on writes (plan journey 3)', () => {
  it('@ADR-0009 revoking a session sends X-CSRF-Token equal to the bootstrap token and the row leaves', async () => {
    const user = userEvent.setup();
    await bootAt('/settings/sessions');
    const table = await screen.findByRole('table', { name: 'Your sessions' });
    // The token the page holds is the one bootstrap answered with.
    expect(sessionStore.getState().csrfToken).toBe(csrf);
    const before = within(table).getAllByRole('row').length;

    await user.click(within(table).getByRole('button', { name: 'Revoke Safari on iOS' }));
    const dialog = await screen.findByRole('dialog', { name: 'Revoke this session?' });
    await user.click(within(dialog).getByRole('button', { name: 'Revoke session' }));
    await waitFor(() => {
      expect(within(table).getAllByRole('row')).toHaveLength(before - 1);
    });
    expect(within(table).queryByText('Safari on iOS')).toBeNull();

    // The handler refuses an unsafe request without the token; it accepted this one.
    expect(writes()).toHaveLength(1);
    expect(writes()[0]).toMatchObject({ method: 'DELETE', csrf });
    expect(writes()[0]?.idempotencyKey).toMatch(/^[0-9A-Z]{26}$/);
    const refused = await fetch('/api/v1/me/tokens/0192f3a0-0000-7000-8000-0000000000b1', {
      method: 'DELETE',
    });
    expect(refused.status).toBe(403);
    expect(mockState.tokens.some((t) => t.name === 'cli')).toBe(true);
  });

  it('@SHL-FR-83 creating a token carries the token too, shows the secret once and drops it on close', async () => {
    const user = userEvent.setup();
    await bootAt('/settings/tokens');
    await user.click(await screen.findByRole('button', { name: 'Create token' }));
    const form = await screen.findByRole('dialog', { name: 'Create a token' });
    await user.type(within(form).getByLabelText('Name'), 'Journey bot');
    await user.click(within(form).getByRole('button', { name: 'Create token' }));

    const shown = await screen.findByRole('dialog', { name: 'Token created' });
    const secret = within(shown).getByLabelText<HTMLInputElement>('Your new token').value;
    expect(secret).toMatch(/^hpat_mock_/);
    expect(within(shown).getByText(/You won't see it again/)).toBeVisible();
    expect(writes()).toHaveLength(1);
    expect(writes()[0]).toMatchObject({ method: 'POST', url: '/api/v1/me/tokens', csrf });

    await user.click(within(shown).getByRole('button', { name: 'Done' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(document.body.textContent).not.toContain(secret);
    expect(await screen.findByRole('button', { name: 'Revoke Journey bot' })).toBeVisible();
  });
});

describe('offline is read-only (plan journey 9)', () => {
  const goOffline = () => {
    act(() => {
      window.dispatchEvent(new Event('offline'));
    });
  };
  const goOnline = () => {
    act(() => {
      window.dispatchEvent(new Event('online'));
    });
  };

  it('@ADR-0021 revoke, create, role change and theme save send nothing while offline, nor on reconnect', async () => {
    const user = userEvent.setup();
    const nav = () => screen.getByRole('navigation', { name: 'Settings sections' });
    await bootAt('/settings/sessions');
    await screen.findByRole('table', { name: 'Your sessions' });
    // Load every list while online: offline, a list that was never fetched cannot be shown.
    await user.click(within(nav()).getByRole('link', { name: 'Tokens' }));
    await screen.findByRole('table', { name: 'Your personal access tokens' });
    await user.click(await screen.findByRole('button', { name: 'Account menu ML' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Admin' }));
    // Admin opens at Projects (admin-menu-groups D1); Users is a click away.
    const adminNav = await screen.findByRole('navigation', { name: 'Admin sections' });
    await user.click(await within(adminNav).findByRole('link', { name: 'Users' }));
    await screen.findByRole('table', { name: 'Users' });
    sent.length = 0;
    goOffline();

    // Admin › Users: the role selects are disabled and say why.
    const select = await screen.findByRole('combobox', { name: 'Role of Tom Becker' });
    await waitFor(() => {
      expect(select).toBeDisabled();
    });
    expect(screen.getByText('Offline: changes are disabled until it is over.')).toBeVisible();

    // The theme still applies here, and its save is skipped with a note.
    await user.click(screen.getByRole('button', { name: 'Account menu ML' }));
    await user.click(await screen.findByRole('menuitemradio', { name: 'Dark' }));
    await waitFor(() => {
      expect(document.documentElement.getAttribute('data-theme')).toBe('dark');
    });
    expect(await screen.findByText('Saved on this device only')).toBeInTheDocument();
    expect(mockState.preferences).toEqual(defaultPreferences());
    if (screen.queryByRole('menu')) await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('menu')).toBeNull();
    });

    // Settings › Tokens (from the cache): Create token and Revoke are disabled.
    await user.click(screen.getByRole('button', { name: 'Account menu ML' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Settings' }));
    await user.click(
      within(await screen.findByRole('navigation', { name: 'Settings sections' })).getByRole(
        'link',
        { name: 'Tokens' },
      ),
    );
    const create = await screen.findByRole('button', { name: 'Create token' });
    expect(create).toBeDisabled();
    await user.click(create);
    expect(screen.queryByRole('dialog', { name: 'Create a token' })).toBeNull();
    for (const revoke of screen.getAllByRole('button', { name: /^Revoke / })) {
      expect(revoke).toBeDisabled();
    }

    // Settings › Sessions: Revoke is disabled.
    await user.click(within(nav()).getByRole('link', { name: 'Sessions' }));
    await screen.findByRole('table', { name: 'Your sessions' });
    const revokes = screen.getAllByRole('button', { name: /^Revoke/ });
    for (const revoke of revokes) expect(revoke).toBeDisabled();
    await user.click(revokes[0] as HTMLElement);
    expect(screen.queryByRole('dialog', { name: 'Revoke this session?' })).toBeNull();

    expect(writes()).toHaveLength(0);

    // Back online: nothing was queued, nothing is sent, and the controls work again.
    goOnline();
    await waitFor(() => {
      for (const revoke of screen.getAllByRole('button', { name: /^Revoke/ })) {
        expect(revoke).toBeEnabled();
      }
    });
    await new Promise((r) => setTimeout(r, 500));
    expect(writes()).toHaveLength(0);
    expect(mockState.users.find((u) => u.display_name === 'Tom Becker')?.role).toBe('member');
    expect(mockState.tokens.map((t) => t.name)).toEqual(['cli', 'digest-agent']);
    expect(mockState.sessions).toHaveLength(2);
  });
});
