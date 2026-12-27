import { onlineManager } from '@tanstack/react-query';
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { setDataLayer } from '@/data/current';
import { MOCK_PASSWORD } from '@/mocks/account-admin-fixtures';
import { handlers } from '@/mocks/handlers';
import { endMockSession, mockState, resetMockState } from '@/mocks/state';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { runAxe } from '@/test/axe';

const redirect = vi.hoisted(() => vi.fn<(url: string) => void>());
vi.mock('@/shell/integrations/location', () => ({ assignLocation: redirect }));

const server = setupServer(...handlers);
const requests: { method: string; url: string; body: string }[] = [];

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
  server.events.on('request:start', ({ request }) => {
    void request
      .clone()
      .text()
      .then((body) => {
        requests.push({ method: request.method, url: new URL(request.url).pathname, body });
      });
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
  redirect.mockClear();
});
afterEach(() => {
  server.resetHandlers();
  endMockSession();
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
  setDataLayer(undefined);
});

const NEW_PASSWORD = 'a-much-longer-passphrase';
const writes = () => requests.filter((r) => r.method !== 'GET');
const open = (url = '/settings/account', role: 'admin' | 'member' | 'guest' = 'member') =>
  renderShell(url, { api: signed.api, role });
const stepUpHref = `/auth/login?step_up=1&return=${encodeURIComponent('/settings/account')}`;

describe('Settings > My account: the section', () => {
  it.each(['admin', 'member', 'guest'] as const)('renders for a %s', async (role) => {
    await open('/settings/account', role);
    expect(await screen.findByRole('heading', { level: 2, name: 'My account' })).toBeVisible();
    expect(await screen.findByRole('heading', { name: 'Password' })).toBeVisible();
    expect(await screen.findByRole('heading', { name: 'Sign-in methods' })).toBeVisible();
  });

  it('links to Sessions', async () => {
    await open();
    const region = await screen.findByRole('region', { name: 'My account' });
    expect(await within(region).findByRole('link', { name: 'See sessions' })).toHaveAttribute(
      'href',
      '/settings/sessions',
    );
  });

  it('has no accessibility violations', async () => {
    const { container } = await open();
    await screen.findByRole('heading', { name: 'Sign-in methods' });
    await screen.findByText('Google');
    expect(await runAxe(container)).toEqual([]);
  });

  it('shows an error with Retry when the reads fail', async () => {
    server.use(
      http.get('/api/v1/me/password', () => new HttpResponse(null, { status: 500 })),
      http.get('/api/v1/me/sign-in-methods', () => new HttpResponse(null, { status: 500 })),
    );
    await open();
    expect(await screen.findByText("Couldn't load your password settings")).toBeVisible();
    expect(await screen.findByText("Couldn't load your sign-in methods")).toBeVisible();
    expect(screen.getAllByRole('button', { name: 'Retry' })).toHaveLength(2);
  });
});

describe('My account > PasswordCard', () => {
  it('asks for the current password when one is set', async () => {
    await open();
    expect(await screen.findByLabelText('Current password')).toBeVisible();
    expect(screen.getByLabelText('New password')).toHaveAttribute('autocomplete', 'new-password');
    expect(screen.getByRole('button', { name: 'Change password' })).toBeVisible();
  });

  it('is "Set a password" without a current-password field when none is set', async () => {
    mockState.account.passwordSet = false;
    mockState.account.passwordChangedAt = null;
    await open();
    expect(await screen.findByRole('heading', { name: 'Set a password' })).toBeVisible();
    expect(screen.queryByLabelText('Current password')).toBeNull();
    expect(screen.getByRole('button', { name: 'Set password' })).toBeVisible();
  });

  it('shows the strength hint while typing', async () => {
    const user = userEvent.setup();
    await open();
    const field = await screen.findByLabelText('New password');
    expect(screen.getByText('At least 12 characters')).toBeVisible();
    await user.type(field, 'short');
    expect(screen.getByText('Too short: use at least 12 characters')).toBeVisible();
    await user.type(field, 'enough1');
    expect(screen.getByText('Fine')).toBeVisible();
  });

  it('keeps the button off until there is something to send', async () => {
    const user = userEvent.setup();
    await open();
    const button = await screen.findByRole('button', { name: 'Change password' });
    expect(button).toBeDisabled();
    await user.type(screen.getByLabelText('New password'), NEW_PASSWORD);
    expect(button).toBeDisabled();
    await user.type(screen.getByLabelText('Current password'), MOCK_PASSWORD);
    expect(button).toBeEnabled();
  });

  it('changes the password, clears the fields and says when', async () => {
    const user = userEvent.setup();
    await open();
    await user.type(await screen.findByLabelText('Current password'), MOCK_PASSWORD);
    await user.type(screen.getByLabelText('New password'), NEW_PASSWORD);
    await user.click(screen.getByRole('button', { name: 'Change password' }));
    expect(await screen.findByText(/Password changed/)).toBeVisible();
    expect(screen.getByLabelText('Current password')).toHaveValue('');
    expect(screen.getByLabelText('New password')).toHaveValue('');
    const [sent] = writes();
    expect(sent?.method).toBe('POST');
    expect(sent?.url).toBe('/api/v1/me/password:change');
    expect(JSON.parse(sent?.body ?? '{}')).toEqual({
      current_password: MOCK_PASSWORD,
      new_password: NEW_PASSWORD,
    });
  });

  it('sends no current password for the first one', async () => {
    mockState.account.passwordSet = false;
    mockState.account.passwordChangedAt = null;
    const user = userEvent.setup();
    await open();
    await user.type(await screen.findByLabelText('New password'), NEW_PASSWORD);
    await user.click(screen.getByRole('button', { name: 'Set password' }));
    expect(await screen.findByText(/Password changed/)).toBeVisible();
    expect(JSON.parse(writes()[0]?.body ?? '{}')).toEqual({ new_password: NEW_PASSWORD });
    expect(await screen.findByRole('heading', { name: 'Password' })).toBeVisible();
  });

  it('shows a wrong current password under that field (422 /current_password incorrect)', async () => {
    const user = userEvent.setup();
    await open();
    await user.type(await screen.findByLabelText('Current password'), 'not-the-password');
    await user.type(screen.getByLabelText('New password'), NEW_PASSWORD);
    await user.click(screen.getByRole('button', { name: 'Change password' }));
    const message = await screen.findByText('That is not your current password.');
    expect(message).toBeVisible();
    expect(screen.getByLabelText('Current password')).toHaveAttribute('aria-invalid', 'true');
    expect(screen.getByLabelText('Current password')).toHaveValue('not-the-password');
  });

  it.each([
    ['passwordpassword', 'That password is too common. Choose another.'],
    ['x'.repeat(5), 'That password is too short. Use at least 12 characters.'],
  ])(
    'shows the policy answer for %s under the new password (422 /new_password)',
    async (value, text) => {
      const user = userEvent.setup();
      await open();
      await user.type(await screen.findByLabelText('Current password'), MOCK_PASSWORD);
      await user.type(screen.getByLabelText('New password'), value);
      await user.click(screen.getByRole('button', { name: 'Change password' }));
      expect(await screen.findByText(text)).toBeVisible();
      expect(screen.getByLabelText('New password')).toHaveAttribute('aria-invalid', 'true');
    },
  );

  it('answers step_up_required with the prompt and keeps what was typed', async () => {
    mockState.stepUpRequired = true;
    const user = userEvent.setup();
    await open();
    await user.type(await screen.findByLabelText('Current password'), MOCK_PASSWORD);
    await user.type(screen.getByLabelText('New password'), NEW_PASSWORD);
    await user.click(screen.getByRole('button', { name: 'Change password' }));
    const prompt = await screen.findByRole('alert');
    expect(within(prompt).getByText("Confirm it's you")).toBeVisible();
    expect(within(prompt).getByRole('link', { name: 'Sign in again' })).toHaveAttribute(
      'href',
      stepUpHref,
    );
    expect(screen.getByLabelText('New password')).toHaveValue(NEW_PASSWORD);
    expect(writes()).toHaveLength(1);
  });

  it('is off while offline: nothing is sent', async () => {
    const user = userEvent.setup();
    await open();
    await user.type(await screen.findByLabelText('Current password'), MOCK_PASSWORD);
    await user.type(screen.getByLabelText('New password'), NEW_PASSWORD);
    act(() => {
      onlineManager.setOnline(false);
    });
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Change password' })).toBeDisabled();
    });
    expect(writes()).toHaveLength(0);
  });
});

describe('My account > MethodsCard', () => {
  it('lists the password and each linked provider by name, never by id', async () => {
    await open();
    const card = await screen.findByRole('region', { name: 'Sign-in methods' });
    expect(await within(card).findByText('Password')).toBeVisible();
    expect(within(card).getByText('In use')).toBeVisible();
    expect(within(card).getByText('Google')).toBeVisible();
    expect(within(card).queryByText('google')).toBeNull();
    expect(within(card).getByRole('button', { name: 'Unlink Google' })).toBeVisible();
    expect(within(card).getByText(/Linked 2 Sept? 2026/)).toBeVisible();
  });

  it('says when no password is set', async () => {
    mockState.account.passwordSet = false;
    await open();
    const card = await screen.findByRole('region', { name: 'Sign-in methods' });
    expect(await within(card).findByText('No password yet')).toBeVisible();
    expect(within(card).getByText('Not set')).toBeVisible();
  });

  it('says when an admin turned password sign-in off', async () => {
    mockState.account.passwordEnabled = false;
    await open();
    const card = await screen.findByRole('region', { name: 'Sign-in methods' });
    expect(await within(card).findByText('Turned off by an admin')).toBeVisible();
    expect(within(card).queryByText('In use')).toBeNull();
  });

  it('offers the providers that can be linked and starts the link with the browser redirect', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(await screen.findByRole('button', { name: 'Link Acme SSO' }));
    await waitFor(() => {
      expect(redirect).toHaveBeenCalledWith('/settings/account?linked=1');
    });
    const [sent] = writes();
    expect(sent?.method).toBe('POST');
    expect(sent?.url).toBe('/api/v1/me/sign-in-methods/acme-sso:link');
    expect(redirect).toHaveBeenCalledTimes(1);
  });

  it('shows the step-up prompt for a link and does not navigate', async () => {
    mockState.stepUpRequired = true;
    const user = userEvent.setup();
    await open();
    await user.click(await screen.findByRole('button', { name: 'Link Acme SSO' }));
    const prompt = await screen.findByRole('alert');
    expect(within(prompt).getByRole('link', { name: 'Sign in again' })).toHaveAttribute(
      'href',
      stepUpHref,
    );
    expect(redirect).not.toHaveBeenCalled();
  });

  it('says so when every provider is linked', async () => {
    mockState.account.identities = [
      ...mockState.account.identities,
      {
        id: '0192f3a0-0000-7000-8000-0000000000c1',
        slug: 'acme-sso',
        provider_name: 'Acme SSO',
        preset: null,
        linked_at: '2026-10-04T10:00:00Z',
        last_login_at: null,
      },
    ];
    await open();
    expect(await screen.findByText('Every available provider is linked.')).toBeVisible();
    expect(screen.queryByRole('button', { name: /^Link / })).toBeNull();
  });

  it('asks before unlinking: Cancel sends nothing, Unlink removes the row and offers it again', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(await screen.findByRole('button', { name: 'Unlink Google' }));
    expect(screen.getByText('Unlink Google? You will no longer sign in with it.')).toBeVisible();
    expect(writes()).toHaveLength(0);
    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(screen.queryByText(/You will no longer sign in with it/)).toBeNull();
    expect(writes()).toHaveLength(0);

    await user.click(screen.getByRole('button', { name: 'Unlink Google' }));
    await user.click(screen.getByRole('button', { name: 'Unlink' }));
    expect(await screen.findByRole('button', { name: 'Link Google' })).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Unlink Google' })).toBeNull();
    const [sent] = writes();
    expect(sent?.method).toBe('DELETE');
    expect(sent?.url).toBe('/api/v1/me/sign-in-methods/google');
  });

  it('shows "This is your only way to sign in" for the last method (409 last_sign_in_method)', async () => {
    mockState.account.passwordSet = false;
    // The default fixture holds passkeys, which now count as a way in (OS6g-4).
    mockState.passkeys.items = [];
    const user = userEvent.setup();
    await open();
    await user.click(await screen.findByRole('button', { name: 'Unlink Google' }));
    await user.click(screen.getByRole('button', { name: 'Unlink' }));
    expect(await screen.findByText(/This is your only way to sign in/)).toBeVisible();
    expect(screen.getByRole('button', { name: 'Unlink Google' })).toBeVisible();
  });

  it('shows the step-up prompt for an unlink', async () => {
    mockState.stepUpRequired = true;
    const user = userEvent.setup();
    await open();
    await user.click(await screen.findByRole('button', { name: 'Unlink Google' }));
    await user.click(screen.getByRole('button', { name: 'Unlink' }));
    const prompt = await screen.findByRole('alert');
    expect(within(prompt).getByText("Confirm it's you")).toBeVisible();
  });

  it('confirms a link that just finished (?linked=1) and can be dismissed', async () => {
    const user = userEvent.setup();
    await open('/settings/account?linked=1');
    const text = await screen.findByText(/Sign-in method linked/);
    const note = text.closest<HTMLElement>('[role="status"]');
    expect(note).not.toBeNull();
    await user.click(within(note as HTMLElement).getByRole('button', { name: 'Dismiss' }));
    expect(screen.queryByText(/Sign-in method linked/)).toBeNull();
  });

  it('shows no confirmation without ?linked=1', async () => {
    await open();
    await screen.findByRole('button', { name: 'Unlink Google' });
    expect(screen.queryByText(/Sign-in method linked/)).toBeNull();
  });
});

describe('Settings > My account: the passkeys row (OS6h seam)', () => {
  const passkeyReads = () =>
    requests.filter((r) => r.method === 'GET' && r.url === '/api/v1/me/passkeys');

  it('is hidden while the passkey method is off', async () => {
    mockState.passkeys.enabled = false;
    await open();
    await screen.findByText('Google');
    await waitFor(() => {
      expect(passkeyReads().length).toBeGreaterThan(0);
    });
    expect(screen.queryByRole('link', { name: 'Manage passkeys' })).not.toBeInTheDocument();
  });

  it('is shown with a link to the Passkeys tab while the method is on', async () => {
    await open();
    expect(await screen.findByRole('link', { name: 'Manage passkeys' })).toHaveAttribute(
      'href',
      '/settings/passkeys',
    );
  });

  it('shows the number of registered passkeys', async () => {
    await open();
    expect(
      await screen.findByText(`${String(mockState.passkeys.items.length)} passkeys registered`),
    ).toBeVisible();
  });

  it('says "No passkeys yet" when none is registered', async () => {
    mockState.passkeys.items = [];
    await open();
    expect(await screen.findByText('No passkeys yet')).toBeVisible();
  });
});

describe('Settings > My account: the count of methods in use (OS6g-3 S4)', () => {
  const optionsWith = (magicLink: boolean) =>
    http.get('/auth/options', () =>
      HttpResponse.json({
        instance_name: 'Example Co',
        setup: 'complete',
        admin_exists: true,
        mail: true,
        password: true,
        passkey: true,
        magic_link: magicLink,
        providers: [],
        signup: 'invite',
        signup_email: false,
      }),
    );

  it('counts the password, the linked provider and registered passkeys while the method is on', async () => {
    server.use(optionsWith(false));
    await open();
    expect(await screen.findByText('3 methods in use')).toBeVisible();
  });

  it('does not count passkeys while the passkey method is off', async () => {
    server.use(optionsWith(false));
    mockState.passkeys.enabled = false;
    await open();
    expect(await screen.findByText('2 methods in use')).toBeVisible();
  });

  it('does not count the passkey method when the person has registered none', async () => {
    server.use(optionsWith(false));
    mockState.passkeys.items = [];
    await open();
    expect(await screen.findByText('2 methods in use')).toBeVisible();
  });

  it('counts the email link while it is on', async () => {
    server.use(optionsWith(true));
    await open();
    expect(await screen.findByText('4 methods in use')).toBeVisible();
  });
});
