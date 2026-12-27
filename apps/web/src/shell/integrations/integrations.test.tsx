import { parseQueryKey } from '@wrapt/api-client/query';
import { onlineManager } from '@tanstack/react-query';
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { setDataLayer } from '@/data/current';
import { takeNotifications } from '@/data/notify';
import { handlers } from '@/mocks/handlers';
import {
  resetMockIntegrations,
  setMockCatalogConfigured,
  setMockConnectionStatus,
} from '@/mocks/integrations';
import { endMockSession, resetMockState } from '@/mocks/state';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { runAxe } from '@/test/axe';
import { connectionsQuery } from './queries';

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

const GITHUB_ID = '0192f3a0-0000-7000-8000-0000000c0001';
const GRANOLA_ID = '0192f3a0-0000-7000-8000-0000000c0002';
const INES_LOGIN_ID = '0192f3a0-0000-7000-8000-0000000c0003';
const OMAR_LOGIN_ID = '0192f3a0-0000-7000-8000-0000000c0004';
let signed: MockSignedIn;

beforeEach(() => {
  sessionStorage.clear();
  resetMockState();
  resetMockIntegrations();
  signed = signInMock(0);
  requests.length = 0;
  takeNotifications();
});
afterEach(() => {
  server.resetHandlers();
  endMockSession();
  onlineManager.setOnline(true);
  setDataLayer(undefined);
  vi.useRealTimers();
});

/** A toast is also a `dialog`; the forms are named by their verb. */
const noDialog = () => {
  expect(screen.queryByRole('dialog', { name: /^(Connect|Reconnect|Disconnect) / })).toBeNull();
};
const disconnectViaApi = (id: string) =>
  signed.api.request('POST', '/api/v1/integrations/connections/{id}:disconnect', {
    pathParams: { id },
  });
const writes = () =>
  requests
    .filter((r) => r.method === 'POST')
    .map((r) => ({ url: r.url, body: r.body === '' ? {} : (JSON.parse(r.body) as unknown) }));
const open = () => renderShell('/admin/integrations', { api: signed.api });
const card = async (name: RegExp | string) => {
  const found = await screen.findByRole('region', { name });
  return within(found);
};

describe('Admin → Integrations cards', () => {
  it('renders one card per connection and a Not connected card per unconnected connector', async () => {
    await open();
    const github = await card(/^GitHub/);
    const granola = await card(/^Granola/);
    const acme = await card(/^Acme/);
    expect(screen.queryByRole('region', { name: /Google/ })).toBeNull();

    expect(github.getByText('Active')).toBeVisible();
    expect(github.getByText('Configured by environment')).toBeVisible();
    expect(github.getByText(/acme-labs/)).toBeVisible();
    expect(github.getByText('4200001')).toBeVisible();
    expect(github.getByText(/connected /)).toBeVisible();
    expect(github.getByText('Permissions')).toBeVisible();
    for (const p of [
      'actions:read',
      'checks:read',
      'contents:write',
      'metadata:read',
      'pull_requests:write',
    ])
      expect(github.getByText(p)).toBeVisible();
    expect(github.getByText('Organization')).toBeVisible();
    expect(github.getByText('None')).toBeVisible();
    expect(github.getByText('/v1/github/whk_7Qm2xR9t')).toBeVisible();
    expect(github.getByRole('button', { name: 'Copy the webhook path' })).toBeVisible();
    expect(github.getByText('Pull requests')).toBeVisible();
    expect(github.getByText('github_branch')).toBeVisible();
    expect(github.getAllByText('Idle')).toHaveLength(2);
    expect(github.getByRole('button', { name: 'Reconnect' })).toBeVisible();
    expect(github.getByRole('button', { name: 'Disconnect' })).toBeVisible();

    expect(granola.getByText('Needs reconnect')).toBeVisible();
    expect(granola.getByText('The provider rejected the credentials')).toBeVisible();
    expect(granola.getAllByText('unauthorized')).toHaveLength(2);
    expect(granola.queryByText('Permissions')).toBeNull();
    expect(granola.queryByText('Scopes')).toBeNull();
    expect(granola.getAllByText('Paused')).toHaveLength(2);

    expect(acme.getByText('Not connected')).toBeVisible();
    expect(acme.getByRole('button', { name: 'Connect' })).toBeEnabled();
    expect(acme.queryByText('Account')).toBeNull();
  });

  it('copies the webhook path', async () => {
    const user = userEvent.setup();
    const writeText = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue();
    await open();
    await user.click(
      within(await screen.findByRole('region', { name: /^GitHub/ })).getByRole('button', {
        name: 'Copy the webhook path',
      }),
    );
    expect(writeText).toHaveBeenCalledWith('/v1/github/whk_7Qm2xR9t');
    await waitFor(() => {
      expect(takeNotifications().map((n) => n.title)).toContain('Webhook path copied');
    });
  });

  it('shows Not configured with a disabled Connect and no body', async () => {
    setMockCatalogConfigured('acme', false);
    await open();
    const acme = await card(/^Acme/);
    expect(acme.getByText('Not configured')).toBeVisible();
    expect(acme.getByRole('button', { name: 'Connect' })).toBeDisabled();
    expect(acme.queryByText('Account')).toBeNull();
    expect(
      acme.getByText(/Connect is off because this server is not set up for Acme/),
    ).toBeVisible();
    expect(acme.getByRole('button', { name: 'Connect' })).toHaveAccessibleDescription(
      /not set up for Acme/,
    );
    await userEvent.setup().click(acme.getByRole('button', { name: 'Connect' }));
    noDialog();
    expect(writes()).toEqual([]);
  });

  it('renders two GitHub connections as two cards and Disconnect targets the right id', async () => {
    const second = await signed.api.request('POST', '/api/v1/integrations/connections:connect', {
      body: { provider: 'github', scope_kind: 'org', config: { installation_id: '777' } },
    });
    const secondId = (second.data as { id: string }).id;
    const user = userEvent.setup();
    await open();
    await waitFor(() => {
      expect(screen.getAllByRole('region', { name: /^GitHub/ })).toHaveLength(2);
    });
    requests.length = 0;
    const secondCard = screen
      .getAllByRole('region', { name: /^GitHub/ })
      .find((r) => within(r).queryByText('777'));
    if (!secondCard) throw new Error('no second card');
    const target = within(secondCard);
    await user.click(target.getByRole('button', { name: 'Disconnect' }));
    await user.click(
      within(await screen.findByRole('dialog', { name: 'Disconnect GitHub?' })).getByRole(
        'button',
        {
          name: 'Disconnect',
        },
      ),
    );
    await waitFor(() => {
      expect(writes().map((w) => w.url)).toEqual([
        `/api/v1/integrations/connections/${secondId}:disconnect`,
      ]);
    });
    await waitFor(noDialog);
  });

  it('shows the most recently updated connection of a provider whose connections are all revoked', async () => {
    await disconnectViaApi(GITHUB_ID);
    const second = await signed.api.request('POST', '/api/v1/integrations/connections:connect', {
      body: { provider: 'github', scope_kind: 'org', config: { installation_id: '777' } },
    });
    const secondId = (second.data as { id: string }).id;
    await disconnectViaApi(secondId);
    await open();
    const cards = await screen.findAllByRole('region', { name: /^GitHub/ });
    expect(cards).toHaveLength(1);
    const github = within(cards[0] as HTMLElement);
    expect(github.getByText('777')).toBeVisible();
    expect(github.getByText('Revoked')).toBeVisible();
    expect(github.getByRole('button', { name: 'Connect' })).toBeVisible();
  });
});

describe('Connect and Reconnect', () => {
  it('prefills Granola from the connection, sends only the key when the settings are untouched, then closes', async () => {
    const user = userEvent.setup();
    await open();
    await user.click((await card(/^Granola/)).getByRole('button', { name: 'Reconnect' }));
    const dialog = await screen.findByRole('dialog', { name: 'Reconnect Granola' });
    expect(within(dialog).getByLabelText(/^Folder id/)).toHaveValue('fol_8Kd2mQ4xZ7pL1v');
    expect(within(dialog).getByLabelText(/^Backfill days/)).toHaveValue('120');
    expect(within(dialog).getByLabelText(/^Reconcile lookback days/)).toHaveValue('45');
    const key = within(dialog).getByLabelText(/^API key/);
    expect(key).toHaveValue('');
    expect(key).toHaveAttribute('type', 'password');
    expect(key).toHaveAttribute('placeholder', 'Unchanged');
    expect(within(dialog).getByText('Write-only')).toBeVisible();
    await user.type(key, 'new-key');
    requests.length = 0;
    await user.click(within(dialog).getByRole('button', { name: 'Reconnect' }));
    await waitFor(() => {
      noDialog();
    });
    expect(writes()).toEqual([
      {
        url: `/api/v1/integrations/connections/${GRANOLA_ID}:connect`,
        body: { secrets: { api_key: 'new-key' } },
      },
    ]);
    expect(await (await card(/^Granola/)).findByText('Active')).toBeVisible();
    expect(await screen.findByText('Granola reconnected')).toBeVisible();
  });

  it('sends the whole config, keeping the non-default values, when the folder changes', async () => {
    const user = userEvent.setup();
    await open();
    await user.click((await card(/^Granola/)).getByRole('button', { name: 'Reconnect' }));
    const dialog = await screen.findByRole('dialog', { name: 'Reconnect Granola' });
    const folder = within(dialog).getByLabelText(/^Folder id/);
    await user.clear(folder);
    await user.type(folder, 'fol_zyxwvutsrq9876');
    await user.type(within(dialog).getByLabelText(/^API key/), 'k');
    requests.length = 0;
    await user.click(within(dialog).getByRole('button', { name: 'Reconnect' }));
    await waitFor(() => {
      expect(writes()).toHaveLength(1);
    });
    expect(writes()[0]?.body).toEqual({
      config: { folder_id: 'fol_zyxwvutsrq9876', backfill_days: 120, reconcile_lookback_days: 45 },
      secrets: { api_key: 'k' },
    });
  });

  it('shows the provider_rejected message when the reconnect is refused, and keeps the dialog', async () => {
    const user = userEvent.setup();
    await open();
    await user.click((await card(/^Granola/)).getByRole('button', { name: 'Reconnect' }));
    const dialog = await screen.findByRole('dialog', { name: 'Reconnect Granola' });
    await user.click(within(dialog).getByRole('button', { name: 'Reconnect' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'Granola rejected the credentials.',
    );
    expect(within(dialog).getByLabelText(/^Backfill days/)).toHaveValue('120');
  });

  it('blocks an Acme Connect on a missing required field, then connects', async () => {
    const user = userEvent.setup();
    await open();
    await user.click((await card(/^Acme/)).getByRole('button', { name: 'Connect' }));
    const dialog = await screen.findByRole('dialog', { name: 'Connect Acme' });
    // The organization connection needs the product: only the environment is optional.
    expect(within(dialog).getAllByText('(optional)')).toHaveLength(1);
    await user.type(within(dialog).getByLabelText(/^Base URL/), 'https://acme.example');
    await user.type(within(dialog).getByLabelText(/^Token/), 'tok');
    requests.length = 0;
    await user.click(within(dialog).getByRole('button', { name: 'Connect' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent('Product id is required.');
    expect(writes()).toEqual([]);
    await user.type(within(dialog).getByLabelText(/^Product id/), 'prod_1');
    await user.click(within(dialog).getByRole('button', { name: 'Connect' }));
    await waitFor(() => {
      noDialog();
    });
    expect(writes()).toEqual([
      {
        url: '/api/v1/integrations/connections:connect',
        body: {
          provider: 'acme',
          scope_kind: 'org',
          config: { base_url: 'https://acme.example', product_id: 'prod_1' },
          secrets: { token: 'tok' },
        },
      },
    ]);
    const acme = await card(/^Acme/);
    expect(await acme.findByText('Active')).toBeVisible();
    expect(acme.getByRole('button', { name: 'Reconnect' })).toBeVisible();
  });

  it('shows the step-up prompt when a write answers step_up_required', async () => {
    server.use(
      http.post('/api/v1/integrations/connections/:id\\:connect', () =>
        HttpResponse.json(
          { type: 'x', title: 'Step up', status: 403, code: 'step_up_required' },
          { status: 403, headers: { 'Content-Type': 'application/problem+json' } },
        ),
      ),
    );
    const user = userEvent.setup();
    await open();
    await user.click((await card(/^Granola/)).getByRole('button', { name: 'Reconnect' }));
    const dialog = await screen.findByRole('dialog', { name: 'Reconnect Granola' });
    await user.click(within(dialog).getByRole('button', { name: 'Reconnect' }));
    const prompt = await within(dialog).findByRole('alert');
    expect(within(prompt).getByText("Confirm it's you")).toBeVisible();
    expect(within(prompt).getByRole('link', { name: 'Sign in again' })).toHaveAttribute(
      'href',
      `/auth/login?step_up=1&return=${encodeURIComponent('/admin/integrations')}`,
    );
  });
});

describe('Disconnect', () => {
  it('warns only for a connection declared by the environment, and moves the card to Revoked with Connect', async () => {
    const user = userEvent.setup();
    await open();
    await user.click((await card(/^Granola/)).getByRole('button', { name: 'Disconnect' }));
    let dialog = await screen.findByRole('dialog', { name: 'Disconnect Granola?' });
    expect(within(dialog).queryByText(/Configured by environment/)).toBeNull();
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      noDialog();
    });

    await user.click((await card(/^GitHub/)).getByRole('button', { name: 'Disconnect' }));
    dialog = await screen.findByRole('dialog', { name: 'Disconnect GitHub?' });
    expect(
      within(dialog).getByText(
        'Configured by environment: the server connects it again at its next start.',
      ),
    ).toBeVisible();
    requests.length = 0;
    await user.click(within(dialog).getByRole('button', { name: 'Disconnect' }));
    await waitFor(() => {
      noDialog();
    });
    expect(writes().map((w) => w.url)).toEqual([
      `/api/v1/integrations/connections/${GITHUB_ID}:disconnect`,
    ]);
    const github = await card(/^GitHub/);
    expect(await github.findByText('Revoked')).toBeVisible();
    expect(github.getByRole('button', { name: 'Connect' })).toBeVisible();
    expect(github.queryByRole('button', { name: 'Disconnect' })).toBeNull();
  });
});

describe('Background changes (plan D6b)', () => {
  it('shows a server-side status change after the poll interval', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    await open();
    const github = await card(/^GitHub/);
    expect(await github.findByText('Active')).toBeVisible();
    setMockConnectionStatus(GITHUB_ID, 'error', 'The installation was suspended');
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_500);
    });
    await waitFor(() => {
      expect(github.getByText('Error')).toBeVisible();
    });
    expect(github.getByText('The installation was suspended')).toBeVisible();
  });

  it('reads through the factories: the keys are shell aux keys', () => {
    expect(parseQueryKey(connectionsQuery(signed.api).queryKey)?.kind).toBe('aux');
  });
});

describe('Admin → Integrations: People on the GitHub card (github_user)', () => {
  const people = () => card(/^GitHub \(/);
  /** The People table: the card has the sync-stream table too. */
  const peopleTable = (github: Awaited<ReturnType<typeof card>>) => {
    const table = github.getByRole('columnheader', { name: 'People' }).closest('table');
    if (!table) throw new Error('no People table');
    return within(table);
  };

  it('lists the people who connected their own GitHub login, by name, with the source tag', async () => {
    await open();
    const github = await people();
    const table = peopleTable(github);
    expect(table.getAllByRole('columnheader').map((h) => h.textContent)).toEqual([
      'People',
      'GitHub login',
      'Source',
    ]);
    const rows = table.getAllByRole('row').slice(1);
    expect(
      rows.map((r) =>
        within(r)
          .getAllByRole('cell')
          .map((c) => c.textContent),
      ),
    ).toEqual([
      ['Ines Moreau', 'ines-moreau-example', 'Own connection'],
      ['Omar Haddad', 'omar-haddad-example', 'Own connection'],
    ]);
    expect(
      github.getByText(
        'People connect their own GitHub login in Settings, My connections. An own connection wins over an admin mapping.',
      ),
    ).toBeVisible();
    // The mapping lives in the tasks.github setting, which this screen does not read.
    expect(github.queryByText('Admin mapping')).toBeNull();
  });

  it('adds the admin once she connects her own login, and drops a disconnected person', async () => {
    await signed.api.request('POST', '/api/v1/integrations/connections:connect', {
      body: { provider: 'github_user', scope_kind: 'user' },
    });
    setMockConnectionStatus(OMAR_LOGIN_ID, 'revoked', 'Disconnected');
    await open();
    const github = await people();
    expect(github.getByText('maya-lind-example')).toBeVisible();
    expect(github.getByText('Ines Moreau')).toBeVisible();
    expect(github.queryByText('Omar Haddad')).toBeNull();
    expect(github.queryByText('omar-haddad-example')).toBeNull();
  });

  it('shows only the note when nobody has connected a login, and no card for the provider', async () => {
    setMockConnectionStatus(INES_LOGIN_ID, 'revoked', 'Disconnected');
    setMockConnectionStatus(OMAR_LOGIN_ID, 'revoked', 'Disconnected');
    await open();
    const github = await people();
    expect(github.queryByRole('columnheader', { name: 'People' })).toBeNull();
    expect(github.getByText(/^People connect their own GitHub login/)).toBeVisible();
    expect(screen.queryByRole('region', { name: /^GitHub account/ })).toBeNull();
  });

  it('has no axe violations', async () => {
    const { container } = await open();
    await people();
    expect(await runAxe(container)).toEqual([]);
  });
});

describe('Access', () => {
  it('never reaches the section for a member', async () => {
    await renderShell('/admin/integrations', { role: 'member', api: signed.api });
    expect(await screen.findByRole('heading', { name: 'Admin is for admins' })).toBeVisible();
    expect(requests.filter((r) => r.url.includes('/integrations/'))).toHaveLength(0);
  });
});
