import { onlineManager } from '@tanstack/react-query';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { setDataLayer } from '@/data/current';
import { initialSessions } from '@/mocks/fixtures';
import { handlers } from '@/mocks/handlers';
import { endMockSession, mockState, resetMockState } from '@/mocks/state';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { defineModule } from '@/shell/sdk';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';

const signOut = vi.hoisted(() => vi.fn(() => Promise.resolve()));
vi.mock('@/boot/sign-out', () => ({ signOut }));

const server = setupServer(...handlers);
const requests: { method: string; url: string; headers: Headers }[] = [];

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
  server.events.on('request:start', ({ request }) => {
    requests.push({ method: request.method, url: request.url, headers: request.headers });
  });
});
afterAll(() => {
  server.close();
});

let signed: MockSignedIn;
beforeEach(() => {
  sessionStorage.clear();
  resetMockState();
  signed = signInMock(0);
  requests.length = 0;
  signOut.mockClear();
});
afterEach(() => {
  server.resetHandlers();
  endMockSession();
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
  setDataLayer(undefined);
});

const writes = () => requests.filter((r) => r.method !== 'GET');

describe('Settings routes (plan 4.8)', () => {
  it('/settings redirects to /settings/profile', async () => {
    const { router } = await renderShell('/settings', { api: signed.api });
    expect(router.state.location.pathname).toBe('/settings/profile');
    expect(await screen.findByRole('heading', { level: 2, name: 'Profile' })).toBeVisible();
  });

  it('lists the shell sections, in order, with the current one marked', async () => {
    await renderShell('/settings/sessions', { api: signed.api });
    const nav = screen.getByRole('navigation', { name: 'Settings sections' });
    const links = within(nav).getAllByRole('link');
    expect(links.map((a) => a.textContent)).toEqual([
      'Profile',
      'My account',
      'Appearance',
      'Shortcuts',
      'Notifications',
      'Tokens',
      'Sessions',
      'Passkeys',
      'My connections',
      'Move Wrapt',
    ]);
    expect(
      links.filter((a) => a.getAttribute('aria-current') === 'page').map((a) => a.textContent),
    ).toEqual(['Sessions']);
  });

  it('shows the not-found state inside the layout for an unknown section', async () => {
    await renderShell('/settings/nope', { api: signed.api });
    expect(await screen.findByRole('heading', { name: 'Section not found' })).toBeVisible();
    expect(screen.getByRole('navigation', { name: 'Settings sections' })).toBeVisible();
  });

  it('lists and mounts the sections of modules the viewer can see', async () => {
    const digest = defineModule({
      id: 'tasks',
      label: 'Tasks',
      icon: 'tasks',
      basePath: '/tasks',
      nav: { placement: 'top', order: 20 },
      settings: [
        { id: 'digest', title: 'Task digest', order: 10, Section: () => <p>Digest options</p> },
        {
          id: 'secret',
          title: 'Admin only',
          order: 20,
          roles: ['admin'],
          Section: () => <p>Never</p>,
        },
      ],
    });
    await renderShell('/settings/tasks.digest', {
      api: signed.api,
      role: 'member',
      modules: [digest],
    });
    expect(await screen.findByText('Digest options')).toBeVisible();
    const nav = screen.getByRole('navigation', { name: 'Settings sections' });
    expect(within(nav).getByRole('link', { name: 'Task digest' })).toHaveAttribute(
      'href',
      '/settings/tasks.digest',
    );
    expect(within(nav).queryByRole('link', { name: 'Admin only' })).toBeNull();
  });
});

describe('Settings › Profile (SHL-FR-80)', () => {
  it('shows name, handle, email and time zone from GET /api/v1/me, read only', async () => {
    await renderShell('/settings/profile', { api: signed.api });
    expect(await screen.findByText('Maya Lind')).toBeVisible();
    expect(screen.getByText('@maya')).toBeVisible();
    expect(screen.getByText('maya@wrapt.example')).toBeVisible();
    expect(screen.getByText('Europe/Berlin')).toBeVisible();
    expect(screen.queryByRole('textbox')).toBeNull();
    expect(screen.queryByRole('button', { name: /save|edit/i })).toBeNull();
  });

  it('shows an error with Retry when the read fails, then the profile', async () => {
    server.use(http.get('/api/v1/me', () => new HttpResponse(null, { status: 403 })));
    const user = userEvent.setup();
    await renderShell('/settings/profile', { api: signed.api });
    expect(await screen.findByText("Couldn't load your profile")).toBeVisible();
    server.resetHandlers();
    await user.click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByText('Maya Lind')).toBeVisible();
  });
});

describe('Settings › Sessions (SHL-FR-84)', () => {
  it('lists sessions with the device, sign-in method, dates and a "This device" marker', async () => {
    await renderShell('/settings/sessions', { api: signed.api });
    const table = await screen.findByRole('table', { name: 'Your sessions' });
    const rows = within(table).getAllByRole('row').slice(1);
    expect(rows.length).toBe(mockState.sessions.length);
    expect(within(table).getAllByText('This device')).toHaveLength(1);
    const current = rows.find((r) => within(r).queryByText('This device'));
    expect(current).toBeDefined();
    expect(within(current as HTMLElement).getByRole('button', { name: /^Revoke/ })).toBeVisible();
  });

  it('shows the provider name of a provider session and links to My account (OS6g-2)', async () => {
    server.use(
      http.get('/api/v1/me/sessions', () =>
        HttpResponse.json({
          items: [
            { ...initialSessions('0192f3a0-0000-7000-8000-0000000000a1')[0], current: true },
            {
              id: '0192f3a0-0000-7000-8000-0000000000a9',
              created_at: '2026-10-20T17:20:00Z',
              last_seen_at: '2026-10-22T18:02:00Z',
              ip: '198.51.100.9',
              user_agent:
                'Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/130.0.0.0 Safari/537.36',
              sign_in_method: 'oidc',
              provider_name: 'Acme SSO',
              current: false,
            },
            {
              id: '0192f3a0-0000-7000-8000-0000000000aa',
              created_at: '2026-10-19T17:20:00Z',
              last_seen_at: '2026-10-21T18:02:00Z',
              ip: '198.51.100.10',
              user_agent: 'curl/8.0',
              sign_in_method: 'password',
              current: false,
            },
          ],
          next_cursor: null,
        }),
      ),
    );
    await renderShell('/settings/sessions', { api: signed.api });
    const table = await screen.findByRole('table', { name: 'Your sessions' });
    const rows = within(table).getAllByRole('row').slice(1);
    const acme = rows.find((r) => within(r).queryByText('Chrome on Windows'));
    expect(within(acme as HTMLElement).getByText('Acme SSO')).toBeVisible();
    expect(within(table).queryByText('oidc')).toBeNull();
    const plain = rows.find((r) => within(r).queryByText('curl'));
    expect(within(plain as HTMLElement).getByText('Password')).toBeVisible();
    const region = screen.getByRole('region', { name: 'Sessions' });
    expect(within(region).getByRole('link', { name: 'My account' })).toHaveAttribute(
      'href',
      '/settings/account',
    );
  });

  it('revokes another session after confirmation: the row leaves, the request carries both headers', async () => {
    const user = userEvent.setup();
    await renderShell('/settings/sessions', { api: signed.api });
    const table = await screen.findByRole('table', { name: 'Your sessions' });
    const other = mockState.sessions.find((s) => !s.current);
    if (!other) throw new Error('fixture has no other session');
    const before = within(table).getAllByRole('row').length;
    const row = within(table)
      .getAllByRole('row')
      .find((r) => !within(r).queryByText('This device') && within(r).queryByRole('button'));
    await user.click(within(row as HTMLElement).getByRole('button', { name: /^Revoke/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Revoke this session?' });
    expect(writes()).toHaveLength(0);
    await user.click(within(dialog).getByRole('button', { name: 'Revoke session' }));
    await waitFor(() => {
      expect(within(table).getAllByRole('row')).toHaveLength(before - 1);
    });
    expect(screen.queryByRole('dialog')).toBeNull();
    const [sent] = writes();
    expect(sent?.method).toBe('DELETE');
    expect(sent?.url).toContain(`/api/v1/me/sessions/${other.id}`);
    expect(sent?.headers.get('X-CSRF-Token')).toBe(signed.csrf);
    expect(sent?.headers.get('Idempotency-Key')).toMatch(/^[0-9A-Z]{26}$/);
    expect(signOut).not.toHaveBeenCalled();
  });

  it('Cancel sends nothing', async () => {
    const user = userEvent.setup();
    await renderShell('/settings/sessions', { api: signed.api });
    const buttons = await screen.findAllByRole('button', { name: /^Revoke/ });
    await user.click(buttons[0] as HTMLElement);
    await user.click(await screen.findByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(writes()).toHaveLength(0);
  });

  it('revoking the current session signs out', async () => {
    const user = userEvent.setup();
    await renderShell('/settings/sessions', { api: signed.api });
    await user.click(await screen.findByRole('button', { name: /^Revoke .*\(this device\)/ }));
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByText(/You will be signed out/)).toBeVisible();
    await user.click(within(dialog).getByRole('button', { name: 'Revoke session' }));
    await waitFor(() => {
      expect(signOut).toHaveBeenCalledTimes(1);
    });
  });

  it('keeps the row and shows the failure in the dialog (not optimistic)', async () => {
    server.use(
      http.delete('/api/v1/me/sessions/:id', () => new HttpResponse(null, { status: 403 })),
    );
    const user = userEvent.setup();
    await renderShell('/settings/sessions', { api: signed.api });
    const table = await screen.findByRole('table', { name: 'Your sessions' });
    const before = within(table).getAllByRole('row').length;
    const buttons = await screen.findAllByRole('button', { name: /^Revoke/ });
    await user.click(buttons[0] as HTMLElement);
    const dialog = await screen.findByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: 'Revoke session' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(/can't revoke the session/);
    expect(within(table).getAllByRole('row', { hidden: true })).toHaveLength(before);
  });

  it('shows the empty state', async () => {
    server.use(
      http.get('/api/v1/me/sessions', () => HttpResponse.json({ items: [], next_cursor: null })),
    );
    await renderShell('/settings/sessions', { api: signed.api });
    expect(await screen.findByText('No sessions')).toBeVisible();
  });

  it('shows an error with Retry', async () => {
    server.use(http.get('/api/v1/me/sessions', () => new HttpResponse(null, { status: 403 })));
    await renderShell('/settings/sessions', { api: signed.api });
    expect(await screen.findByText("Couldn't load your sessions")).toBeVisible();
    expect(screen.getByRole('button', { name: 'Retry' })).toBeVisible();
  });
});

describe('Settings › Tokens (SHL-FR-83)', () => {
  async function openCreate(user: ReturnType<typeof userEvent.setup>) {
    await user.click(await screen.findByRole('button', { name: 'Create token' }));
    return screen.findByRole('dialog', { name: 'Create a token' });
  }

  it('lists name, scopes, created, expires and last used', async () => {
    await renderShell('/settings/tokens', { api: signed.api });
    const table = await screen.findByRole('table', { name: 'Your personal access tokens' });
    const first = mockState.tokens[0];
    if (!first) throw new Error('fixture has no tokens');
    const row = within(table).getByRole('row', { name: new RegExp(first.name) });
    expect(within(row).getByRole('button', { name: `Revoke ${first.name}` })).toBeVisible();
    for (const header of ['Name', 'Scopes', 'Created', 'Expires', 'Last used']) {
      expect(within(table).getByRole('columnheader', { name: header })).toBeVisible();
    }
  });

  it('validates the name (1 to 100 characters) and the expiry (1 to 365 days) before sending', async () => {
    const user = userEvent.setup();
    await renderShell('/settings/tokens', { api: signed.api });
    const dialog = await openCreate(user);
    await user.click(within(dialog).getByRole('button', { name: 'Create token' }));
    expect(await within(dialog).findByText('Use 1 to 100 characters.')).toBeVisible();
    await user.type(within(dialog).getByLabelText('Name'), 'x'.repeat(101));
    const days = within(dialog).getByLabelText('Expires in (days)');
    await user.clear(days);
    await user.type(days, '366');
    await user.click(within(dialog).getByRole('button', { name: 'Create token' }));
    expect(within(dialog).getByText('Use 1 to 100 characters.')).toBeVisible();
    expect(within(dialog).getByText(/whole number from 1 to 365/)).toBeVisible();
    expect(writes()).toHaveLength(0);
  });

  it('needs a scope when scopes are limited', async () => {
    const user = userEvent.setup();
    await renderShell('/settings/tokens', { api: signed.api });
    const dialog = await openCreate(user);
    await user.type(within(dialog).getByLabelText('Name'), 'CI');
    await user.click(within(dialog).getByRole('switch', { name: 'Limit scopes' }));
    await user.click(within(dialog).getByRole('button', { name: 'Create token' }));
    expect(await within(dialog).findByText('Choose at least one scope.')).toBeVisible();
    expect(writes()).toHaveLength(0);
  });

  it('creates a token with the chosen scopes, shows it once with a warning and drops it on close', async () => {
    const user = userEvent.setup();
    await renderShell('/settings/tokens', { api: signed.api });
    const dialog = await openCreate(user);
    await user.type(within(dialog).getByLabelText('Name'), 'Release bot');
    await user.click(within(dialog).getByRole('switch', { name: 'Limit scopes' }));
    await user.click(within(dialog).getByRole('switch', { name: 'tasks:read' }));
    await user.click(within(dialog).getByRole('switch', { name: 'notes:write' }));
    await user.click(within(dialog).getByRole('button', { name: 'Create token' }));

    const shown = await screen.findByRole('dialog', { name: 'Token created' });
    expect(within(shown).getByText(/You won't see it again/)).toBeVisible();
    const field = within(shown).getByLabelText('Your new token');
    expect((field as HTMLInputElement).value).toMatch(/^hpat_mock_/);
    const [sent] = writes();
    expect(sent?.method).toBe('POST');
    expect(sent?.headers.get('X-CSRF-Token')).toBe(signed.csrf);
    expect(mockState.tokens.at(-1)).toMatchObject({
      name: 'Release bot',
      scopes: ['notes:write', 'tasks:read'],
    });

    await user.click(within(shown).getByRole('button', { name: 'Copy' }));
    expect(await within(shown).findByText('Copied.')).toBeVisible();

    await user.click(within(shown).getByRole('button', { name: 'Done' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(screen.queryByDisplayValue(/hpat_mock_/)).toBeNull();
    expect(document.body.textContent).not.toMatch(/hpat_mock_/);
    // The list shows the new token.
    expect(await screen.findByRole('button', { name: 'Revoke Release bot' })).toBeVisible();
    // Opening the dialog again starts from an empty form, not the old token.
    const again = await openCreate(user);
    expect(within(again).getByLabelText('Name')).toHaveValue('');
  });

  it('sends no scopes for the cli default and 90 days by default', async () => {
    const user = userEvent.setup();
    let body: unknown;
    server.use(
      http.post('/api/v1/me/tokens', async ({ request }) => {
        body = await request.json();
        return HttpResponse.json(
          {
            id: 'x',
            token: 'hpat_mock_x',
            name: 'CLI',
            scopes: [],
            expires_at: '2027-01-01T00:00:00Z',
          },
          { status: 201 },
        );
      }),
    );
    await renderShell('/settings/tokens', { api: signed.api });
    const dialog = await openCreate(user);
    await user.type(within(dialog).getByLabelText('Name'), 'CLI');
    await user.click(within(dialog).getByRole('button', { name: 'Create token' }));
    await screen.findByRole('dialog', { name: 'Token created' });
    expect(body).toEqual({ name: 'CLI', expires_in_days: 90 });
  });

  it('revokes after confirmation and removes the row', async () => {
    const user = userEvent.setup();
    await renderShell('/settings/tokens', { api: signed.api });
    const first = mockState.tokens[0];
    if (!first) throw new Error('fixture has no tokens');
    await user.click(await screen.findByRole('button', { name: `Revoke ${first.name}` }));
    const dialog = await screen.findByRole('dialog', { name: 'Revoke this token?' });
    await user.click(within(dialog).getByRole('button', { name: 'Revoke token' }));
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: `Revoke ${first.name}` })).toBeNull();
    });
    expect(writes()[0]?.method).toBe('DELETE');
  });

  it('create answering step_up_required shows the prompt with a link back to /settings/tokens, and keeps the form', async () => {
    mockState.stepUpRequired = true;
    const user = userEvent.setup();
    await renderShell('/settings/tokens', { api: signed.api });
    const dialog = await openCreate(user);
    await user.type(within(dialog).getByLabelText('Name'), 'CI');
    await user.click(within(dialog).getByRole('button', { name: 'Create token' }));
    const prompt = await within(dialog).findByRole('alert');
    expect(within(prompt).getByText("Confirm it's you")).toBeVisible();
    expect(within(prompt).getByRole('link', { name: 'Sign in again' })).toHaveAttribute(
      'href',
      `/auth/login?step_up=1&return=${encodeURIComponent('/settings/tokens')}`,
    );
    expect(within(dialog).getByLabelText('Name')).toHaveValue('CI');
  });

  it('revoke answering step_up_required shows the same prompt', async () => {
    mockState.stepUpRequired = true;
    const user = userEvent.setup();
    await renderShell('/settings/tokens', { api: signed.api });
    const first = mockState.tokens[0];
    if (!first) throw new Error('fixture has no tokens');
    await user.click(await screen.findByRole('button', { name: `Revoke ${first.name}` }));
    const dialog = await screen.findByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: 'Revoke token' }));
    const prompt = await within(dialog).findByRole('alert');
    expect(within(prompt).getByRole('link', { name: 'Sign in again' })).toHaveAttribute(
      'href',
      `/auth/login?step_up=1&return=${encodeURIComponent('/settings/tokens')}`,
    );
    expect(
      screen.getByRole('button', { name: `Revoke ${first.name}`, hidden: true }),
    ).toBeInTheDocument();
  });

  it('shows the server validation message for a field', async () => {
    server.use(
      http.post('/api/v1/me/tokens', () =>
        HttpResponse.json(
          {
            type: 'https://wrapt.example/problems/validation_failed',
            title: 'Invalid token',
            status: 422,
            code: 'validation_failed',
            errors: [{ pointer: '/name', code: 'taken', message: 'That name is taken.' }],
          },
          { status: 422, headers: { 'Content-Type': 'application/problem+json' } },
        ),
      ),
    );
    const user = userEvent.setup();
    await renderShell('/settings/tokens', { api: signed.api });
    const dialog = await openCreate(user);
    await user.type(within(dialog).getByLabelText('Name'), 'CI');
    await user.click(within(dialog).getByRole('button', { name: 'Create token' }));
    expect(await within(dialog).findByText('That name is taken.')).toBeVisible();
  });
});

describe('writes are off while offline and in maintenance (plan D20)', () => {
  it('offline: Revoke and Create token are disabled with "Offline", nothing is sent', async () => {
    const user = userEvent.setup();
    await renderShell('/settings/tokens', { api: signed.api });
    await screen.findByRole('table', { name: 'Your personal access tokens' });
    const before = requests.length;
    onlineManager.setOnline(false);
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Create token' })).toBeDisabled();
    });
    const create = screen.getByRole('button', { name: 'Create token' });
    for (const revoke of screen.getAllByRole('button', { name: /^Revoke / })) {
      expect(revoke).toBeDisabled();
    }
    expect(screen.getByText('Offline: changes are disabled until it is over.')).toBeVisible();
    await user.click(create);
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(requests.length).toBe(before);
    expect(writes()).toHaveLength(0);
  });

  it('read-only maintenance: the session Revoke buttons are disabled with its label', async () => {
    await renderShell('/settings/sessions', { api: signed.api });
    await screen.findByRole('table', { name: 'Your sessions' });
    maintenanceStore.getState().setMaintenance({ read_only: true, message: 'Upgrade' });
    await waitFor(() => {
      for (const revoke of screen.getAllByRole('button', { name: /^Revoke/ })) {
        expect(revoke).toBeDisabled();
      }
    });
    expect(
      screen.getByText('Read-only maintenance: changes are disabled until it is over.'),
    ).toBeVisible();
    expect(writes()).toHaveLength(0);
  });
});
