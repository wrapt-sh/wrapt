import { onlineManager } from '@tanstack/react-query';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { setDataLayer } from '@/data/current';
import { takeNotifications } from '@/data/notify';
import { handlers } from '@/mocks/handlers';
import {
  currentMockConnections,
  resetMockIntegrations,
  setMockCatalogConfigured,
  setMockConnectionStatus,
  setMockEmailGrant,
} from '@/mocks/integrations';
import { resetMockPlugins, setMockPluginState } from '@/mocks/plugins';
import { endMockSession, resetMockState } from '@/mocks/state';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { runAxe } from '@/test/axe';

const redirect = vi.hoisted(() => vi.fn<(url: string) => void>());
vi.mock('./location', () => ({ assignLocation: redirect }));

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
  resetMockIntegrations();
  signed = signInMock(0);
  requests.length = 0;
  redirect.mockClear();
  takeNotifications();
});
afterEach(() => {
  server.resetHandlers();
  resetMockPlugins();
  endMockSession();
  onlineManager.setOnline(true);
  setDataLayer(undefined);
});

const open = (url = '/settings/connections') =>
  renderShell(url, { api: signed.api, role: 'member', userId: signed.userId });
const card = async (name: RegExp | string) => within(await screen.findByRole('region', { name }));
const writes = () =>
  requests
    .filter((r) => r.method === 'POST')
    .map((r) => ({ url: r.url, body: r.body === '' ? {} : (JSON.parse(r.body) as unknown) }));

describe('Settings → My connections', () => {
  it('is named My connections in the Settings navigation', async () => {
    await open();
    const nav = screen.getByRole('navigation', { name: 'Settings sections' });
    expect(within(nav).getByRole('link', { name: 'My connections' })).toBeVisible();
    expect(await screen.findByRole('heading', { name: 'My connections' })).toBeVisible();
  });

  it('lists the Google connector as Not connected, and only the user-scope connectors', async () => {
    await open();
    const google = await card(/^Google Calendar/);
    expect(google.getByText('Not connected')).toBeVisible();
    expect(google.getByRole('button', { name: 'Connect' })).toBeEnabled();
    expect(screen.queryByRole('region', { name: /^GitHub( \(|$)/ })).toBeNull();
  });

  it('lists the Acme card as Not connected, next to Google', async () => {
    await open();
    const acme = await card(/^Acme/);
    expect(acme.getByText('Not connected')).toBeVisible();
    expect(acme.getByRole('button', { name: 'Connect' })).toBeEnabled();
    expect(await card(/^Google Calendar/)).toBeTruthy();
  });

  it('connects a personal Acme key from a base URL and a write-only token', async () => {
    const user = userEvent.setup();
    await open();
    await user.click((await card(/^Acme/)).getByRole('button', { name: 'Connect' }));
    const dialog = await screen.findByRole('dialog', { name: 'Connect Acme' });
    const token = within(dialog).getByLabelText(/^Token/);
    expect(token).toHaveAttribute('type', 'password');
    expect(within(dialog).getByText('Write-only')).toBeVisible();
    // A personal key names no product: Product id and Environment id are both optional.
    expect(within(dialog).getAllByText('(optional)')).toHaveLength(2);
    await user.type(within(dialog).getByLabelText(/^Base URL/), 'https://acme.example');
    await user.type(token, 'acm_ok_example');
    requests.length = 0;
    await user.click(within(dialog).getByRole('button', { name: 'Connect' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Connect Acme' })).toBeNull();
    });
    expect(writes()).toEqual([
      {
        url: '/api/v1/integrations/connections:connect',
        body: {
          provider: 'acme',
          scope_kind: 'user',
          config: { base_url: 'https://acme.example' },
          secrets: { token: 'acm_ok_example' },
        },
      },
    ]);
    const acme = await card(/^Acme/);
    expect(await acme.findByText('Active')).toBeVisible();
    expect(acme.getByText('Acme · Maya Chen')).toBeVisible();
    expect(acme.getByRole('button', { name: 'Disconnect' })).toBeVisible();
  });

  it('shows the error when the Acme key is rejected and keeps the card Not connected', async () => {
    const user = userEvent.setup();
    await open();
    await user.click((await card(/^Acme/)).getByRole('button', { name: 'Connect' }));
    const dialog = await screen.findByRole('dialog', { name: 'Connect Acme' });
    await user.type(within(dialog).getByLabelText(/^Base URL/), 'https://acme.example');
    await user.type(within(dialog).getByLabelText(/^Token/), 'acm_revoked_example');
    await user.click(within(dialog).getByRole('button', { name: 'Connect' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'Acme rejected the credentials.',
    );
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    expect((await card(/^Acme/)).getByText('Not connected')).toBeVisible();
  });

  it("never shows another person's Acme key to the viewer", async () => {
    const tom = signInMock(1);
    await tom.api.request('POST', '/api/v1/integrations/connections:connect', {
      body: {
        provider: 'acme',
        scope_kind: 'user',
        config: { base_url: 'https://acme.example' },
        secrets: { token: 'acm_ok_example' },
      },
    });
    signed = signInMock(0);
    await open();
    const acme = await card(/^Acme/);
    expect(acme.getByText('Not connected')).toBeVisible();
    expect(acme.queryByRole('button', { name: 'Disconnect' })).toBeNull();
  });

  it('posts the user-scope connect and redirects to the authorize URL', async () => {
    const user = userEvent.setup();
    await open();
    await user.click((await card(/^Google Calendar/)).getByRole('button', { name: 'Connect' }));
    await waitFor(() => {
      expect(redirect).toHaveBeenCalledTimes(1);
    });
    expect(writes()).toEqual([
      {
        url: '/api/v1/integrations/connections:connect',
        body: { provider: 'google', scope_kind: 'user' },
      },
    ]);
    expect(redirect.mock.calls[0]?.[0]).toMatch(
      /^\/settings\/connections\?oauth=connected&provider=google&connection=/,
    );
  });

  it("does not show another member's connection to an admin; the admin still sees Connect", async () => {
    // Tom (a member) connects Google; Maya (an admin, the viewer) has not. The API lists both to her.
    const tom = signInMock(1);
    await tom.api.request('POST', '/api/v1/integrations/connections:connect', {
      body: { provider: 'google', scope_kind: 'user' },
    });
    signed = signInMock(0);
    await open();
    const google = await card(/^Google Calendar/);
    expect(google.getByText('Not connected')).toBeVisible();
    expect(google.getByRole('button', { name: 'Connect' })).toBeEnabled();
    expect(google.queryByRole('button', { name: 'Reconnect' })).toBeNull();
    expect(screen.queryByText('Tom Becker')).toBeNull();
    expect(screen.queryByText(/tom@/)).toBeNull();
  });

  it('shows the owner by name and reconnects an active OAuth connection with an empty body', async () => {
    const user = userEvent.setup();
    await signed.api.request('POST', '/api/v1/integrations/connections:connect', {
      body: { provider: 'google', scope_kind: 'user' },
    });
    await open();
    const google = await card(/^Google Calendar/);
    expect(await google.findByText('Maya Lind')).toBeVisible();
    requests.length = 0;
    await user.click(google.getByRole('button', { name: 'Reconnect' }));
    await waitFor(() => {
      expect(redirect).toHaveBeenCalledTimes(1);
    });
    const [only] = writes();
    expect(only?.url).toMatch(/^\/api\/v1\/integrations\/connections\/[^/]+:connect$/);
    expect(only?.body).toEqual({});
  });
});

describe('Settings → My connections: the GitHub account (github_user)', () => {
  const NOTE =
    'Used only to show your name on GitHub activity. Wrapt keeps no GitHub access token.';
  const connectGithub = () =>
    signed.api.request('POST', '/api/v1/integrations/connections:connect', {
      body: { provider: 'github_user', scope_kind: 'user' },
    });

  it('lists the card as Not connected, next to Google and Acme', async () => {
    await open();
    const github = await card(/^GitHub account/);
    expect(github.getByText('Not connected')).toBeVisible();
    expect(github.getByRole('button', { name: 'Connect' })).toBeEnabled();
    expect(github.queryByText(NOTE)).toBeNull();
  });

  it('Connect starts the OAuth flow for the provider github_user and leaves', async () => {
    const user = userEvent.setup();
    await open();
    requests.length = 0;
    await user.click((await card(/^GitHub account/)).getByRole('button', { name: 'Connect' }));
    await waitFor(() => {
      expect(redirect).toHaveBeenCalledTimes(1);
    });
    expect(writes()).toEqual([
      {
        url: '/api/v1/integrations/connections:connect',
        body: { provider: 'github_user', scope_kind: 'user' },
      },
    ]);
    expect(redirect.mock.calls[0]?.[0]).toMatch(
      /^\/settings\/connections\?oauth=connected&provider=github_user&connection=/,
    );
  });

  it('shows the login, the note and no scopes or streams once connected', async () => {
    await connectGithub();
    await open();
    const github = await card(/^GitHub account \(maya-lind-example\)/);
    expect(await github.findByText('Active')).toBeVisible();
    expect(github.getByText('maya-lind-example')).toBeVisible();
    expect(github.getByText(NOTE)).toBeVisible();
    expect(github.getByText('Maya Lind')).toBeVisible();
    expect(github.queryByText('Scopes')).toBeNull();
    expect(github.queryByText('Permissions')).toBeNull();
    expect(github.queryByText('Sync stream')).toBeNull();
    expect(github.getByRole('button', { name: 'Reconnect' })).toBeVisible();
    expect(github.getByRole('button', { name: 'Disconnect' })).toBeVisible();
  });

  it('Reconnect posts to the connection with an empty body', async () => {
    const user = userEvent.setup();
    await connectGithub();
    await open();
    requests.length = 0;
    await user.click((await card(/^GitHub account/)).getByRole('button', { name: 'Reconnect' }));
    await waitFor(() => {
      expect(redirect).toHaveBeenCalledTimes(1);
    });
    const [only] = writes();
    expect(only?.url).toMatch(/^\/api\/v1\/integrations\/connections\/[^/]+:connect$/);
    expect(only?.body).toEqual({});
  });

  it('Disconnect revokes it and the card offers Connect again', async () => {
    const user = userEvent.setup();
    await connectGithub();
    await open();
    await user.click((await card(/^GitHub account/)).getByRole('button', { name: 'Disconnect' }));
    const dialog = await screen.findByRole('dialog', { name: 'Disconnect GitHub account?' });
    await user.click(within(dialog).getByRole('button', { name: 'Disconnect' }));
    expect(await screen.findByText('GitHub account disconnected')).toBeVisible();
    const again = await card(/^GitHub account/);
    expect(await again.findByRole('button', { name: 'Connect' })).toBeEnabled();
  });

  it('says Not configured and disables Connect when the server lacks the GitHub app', async () => {
    setMockCatalogConfigured('github_user', false);
    await open();
    const github = await card(/^GitHub account/);
    expect(github.getByText('Not configured')).toBeVisible();
    expect(github.getByRole('button', { name: 'Connect' })).toBeDisabled();
  });

  it('shows the failure of the OAuth return by the provider name', async () => {
    await open('/settings/connections?oauth=failed&reason=oauth_failed&provider=github_user');
    expect(await screen.findByText('GitHub account sign-in failed. Try again.')).toBeVisible();
  });

  it('has no axe violations not connected', async () => {
    const { container } = await open();
    await card(/^GitHub account/);
    expect(await runAxe(container)).toEqual([]);
  });

  it('has no axe violations connected', async () => {
    await connectGithub();
    const { container } = await open();
    await card(/^GitHub account \(maya-lind-example\)/);
    expect(await runAxe(container)).toEqual([]);
  });
});

describe('OAuth step-up', () => {
  const stepUpRequired = () =>
    HttpResponse.json(
      { type: 'x', title: 'Step up', status: 403, code: 'step_up_required' },
      { status: 403, headers: { 'Content-Type': 'application/problem+json' } },
    );

  const expectPrompt = async () => {
    const prompt = await screen.findByRole('alert');
    expect(within(prompt).getByText("Confirm it's you")).toBeVisible();
    expect(within(prompt).getByRole('link', { name: 'Sign in again' })).toHaveAttribute(
      'href',
      `/auth/login?step_up=1&return=${encodeURIComponent('/settings/connections')}`,
    );
    expect(redirect).not.toHaveBeenCalled();
    expect(takeNotifications()).toEqual([]);
  };

  it('Connect shows the step-up prompt instead of the generic error', async () => {
    server.use(http.post('/api/v1/integrations/connections\\:connect', stepUpRequired));
    const user = userEvent.setup();
    await open();
    await user.click((await card(/^Google Calendar/)).getByRole('button', { name: 'Connect' }));
    await expectPrompt();
  });

  it('Reconnect shows the step-up prompt instead of the generic error', async () => {
    await signed.api.request('POST', '/api/v1/integrations/connections:connect', {
      body: { provider: 'google', scope_kind: 'user' },
    });
    server.use(http.post('/api/v1/integrations/connections/:id\\:connect', stepUpRequired));
    const user = userEvent.setup();
    await open();
    await user.click((await card(/^Google Calendar/)).getByRole('button', { name: 'Reconnect' }));
    await expectPrompt();
  });
});

describe('OAuth return', () => {
  it('toasts the connected provider, refreshes the list and removes the params', async () => {
    await signed.api.request<{ id: string }>('POST', '/api/v1/integrations/connections:connect', {
      body: { provider: 'google', scope_kind: 'user' },
    });
    const list = await signed.api.request<{ id: string }[]>(
      'GET',
      '/api/v1/integrations/connections',
    );
    const id = list.data?.[0]?.id ?? '';
    const { router } = await open(
      `/settings/connections?oauth=connected&provider=google&connection=${id}`,
    );
    expect(await screen.findByText('Google Calendar connected')).toBeVisible();
    await waitFor(() => {
      expect(router.state.location.search).toEqual({});
    });
    expect(await (await card(/^Google Calendar/)).findByText('Active')).toBeVisible();
  });

  it('shows the failure reason message', async () => {
    const { router } = await open(
      '/settings/connections?oauth=failed&reason=access_denied&provider=google',
    );
    expect(await screen.findByText('Access was not granted.')).toBeVisible();
    await waitFor(() => {
      expect(router.state.location.search).toEqual({});
    });
  });

  it('handles the return on Admin → Integrations too', async () => {
    const { router } = await renderShell(
      '/admin/integrations?oauth=failed&reason=state_expired&provider=github',
      { api: signed.api },
    );
    expect(await screen.findByText('The sign-in took too long. Try again.')).toBeVisible();
    await waitFor(() => {
      expect(router.state.location.search).toEqual({});
    });
  });
});

describe('Settings → My connections: the Google email line (ADR-0110)', () => {
  const connectGoogle = (features?: string[]) =>
    signed.api.request('POST', '/api/v1/integrations/connections:connect', {
      body: { provider: 'google', scope_kind: 'user', ...(features ? { features } : {}) },
    });

  it('shows no Email line without a Google connection', async () => {
    await open();
    const google = await card(/^Google Calendar/);
    expect(google.queryByText('Email')).toBeNull();
    expect(google.queryByRole('button', { name: 'Enable email' })).toBeNull();
  });

  it('shows Enabled, the address and the gmail.send scope when email is on', async () => {
    setMockEmailGrant(signed.userId, true);
    await connectGoogle();
    await open();
    const google = await card(/^Google Calendar/);
    expect(await google.findByText('Enabled')).toBeVisible();
    expect(google.getByText('Email')).toBeVisible();
    expect(google.getByText('me@acme.example', { selector: '.font-mono' })).toBeVisible();
    expect(google.getByText(/Only sending: Wrapt never reads your mail\./)).toBeVisible();
    expect(google.getByText('gmail.send')).toBeVisible();
    expect(google.queryByRole('button', { name: 'Enable email' })).toBeNull();
  });

  it('shows no Email line and no Enable email button while Mail is not enabled (PL7)', async () => {
    setMockPluginState('mail', 'disabled');
    setMockEmailGrant(signed.userId, false);
    await connectGoogle();
    await open();
    const google = await card(/^Google Calendar/);
    await waitFor(() => {
      expect(google.queryByText('Email')).toBeNull();
    });
    expect(google.queryByRole('button', { name: 'Enable email' })).toBeNull();
    expect(google.queryByText('Not enabled')).toBeNull();
  });

  it('shows Not enabled with the promise and an Enable email button when it is off', async () => {
    setMockEmailGrant(signed.userId, false);
    await connectGoogle();
    await open();
    const google = await card(/^Google Calendar/);
    expect(await google.findByText('Not enabled')).toBeVisible();
    expect(
      google.getByText(
        'Wrapt asks Google only for permission to send email you write. It never reads your mail.',
      ),
    ).toBeVisible();
    expect(google.getByRole('button', { name: 'Enable email' })).toBeEnabled();
    expect(google.queryByText('gmail.send')).toBeNull();
  });

  it('Enable email reconnects with features and a return_to, then leaves for Google', async () => {
    const user = userEvent.setup();
    setMockEmailGrant(signed.userId, false);
    await connectGoogle();
    await open();
    const google = await card(/^Google Calendar/);
    await google.findByText('Not enabled');
    requests.length = 0;
    await user.click(google.getByRole('button', { name: 'Enable email' }));
    await waitFor(() => {
      expect(redirect).toHaveBeenCalledTimes(1);
    });
    const [only] = writes();
    expect(only?.url).toMatch(/^\/api\/v1\/integrations\/connections\/[^/]+:connect$/);
    expect(only?.body).toEqual({ features: ['email'], return_to: '/settings/connections' });
  });

  it('asks to reconnect Google when the connection needs reauth', async () => {
    const user = userEvent.setup();
    setMockEmailGrant(signed.userId, true);
    await connectGoogle();
    const google = currentMockConnections().find((c) => c.provider === 'google');
    setMockConnectionStatus(google?.id ?? '', 'needs_reauth', 'Google rejected the saved access.');
    await open();
    const card1 = await card(/^Google Calendar/);
    expect(await card1.findByText('Reconnect needed')).toBeVisible();
    expect(card1.getByText('Email works again once Google is reconnected.')).toBeVisible();
    requests.length = 0;
    await user.click(card1.getByRole('button', { name: 'Reconnect Google' }));
    await waitFor(() => {
      expect(redirect).toHaveBeenCalledTimes(1);
    });
    expect(writes()[0]?.body).toEqual({ features: ['email'], return_to: '/settings/connections' });
  });

  it.each([
    ['enabled', 'Email enabled'],
    ['declined', 'Google Calendar connected'],
  ])('shows the toast of ?email=%s on return', async (value, title) => {
    await open(`/settings/connections?oauth=connected&provider=google&email=${value}`);
    expect(await screen.findByText(title)).toBeVisible();
  });
});
