import { onlineManager } from '@tanstack/react-query';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { setDataLayer } from '@/data/current';
import type { SignupRequestView } from '@/mocks/account-admin-fixtures';
import { handlers } from '@/mocks/handlers';
import { problem } from '@/mocks/http';
import { endMockSession, mockState, resetMockState } from '@/mocks/state';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';

const server = setupServer(...handlers);
const sent: {
  method: string;
  url: string;
  body: string;
  ifMatch: string | null;
  status: string | null;
}[] = [];

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
  server.events.on('request:start', ({ request }) => {
    void request
      .clone()
      .text()
      .then((body) => {
        sent.push({
          method: request.method,
          url: new URL(request.url).pathname,
          body,
          ifMatch: request.headers.get('If-Match'),
          status: new URL(request.url).searchParams.get('status'),
        });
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
  sent.length = 0;
});
afterEach(() => {
  server.resetHandlers();
  endMockSession();
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
  setDataLayer(undefined);
});

const writes = () => sent.filter((r) => r.method !== 'GET');
const reads = (suffix: string) => sent.filter((r) => r.method === 'GET' && r.url.endsWith(suffix));
const stepUpHref = `/auth/login?step_up=1&return=${encodeURIComponent('/admin/signin')}`;

async function open() {
  const view = await renderShell('/admin/signin', { api: signed.api, role: 'admin' });
  await screen.findByRole('table', { name: 'Providers' });
  return view;
}

const providerRow = (name: string) => {
  const table = screen.getByRole('table', { name: 'Providers' });
  const row = within(table)
    .getAllByRole('row')
    .find((r) => within(r).queryByText(name) !== null);
  if (!row) throw new Error(`no row for ${name}`);
  return row;
};

/** Password sign-in off everywhere, and Acme SSO off: Google is the last way in. */
const lastWayIn = () => {
  mockState.account.passwordEnabled = false;
  mockState.setup.providers = mockState.setup.providers.map((p) =>
    p.kind === 'password' ? { ...p, enabled: false } : p,
  );
};

describe('Admin > Sign-in: the section', () => {
  it('has the providers, sign-up and requests cards and an Add provider action', async () => {
    await open();
    expect(await screen.findByRole('heading', { level: 2, name: 'Sign-in' })).toBeVisible();
    expect(screen.getByRole('region', { name: 'Providers' })).toBeVisible();
    expect(screen.getByRole('region', { name: 'Sign-up' })).toBeVisible();
    expect(screen.getByRole('region', { name: 'Requests' })).toBeVisible();
    expect(screen.getByRole('button', { name: 'Add provider' })).toBeVisible();
  });
});

describe('Admin > Sign-in > ProviderTable', () => {
  it('lists the providers in display order with kind, preset, credentials and state', async () => {
    await open();
    const rows = within(screen.getByRole('table', { name: 'Providers' })).getAllByRole('row');
    expect(rows).toHaveLength(4);
    expect(rows[1]).toHaveTextContent('Password');
    expect(rows[2]).toHaveTextContent('Google');
    expect(rows[3]).toHaveTextContent('Acme SSO');
    const google = providerRow('Google');
    // The slug under the name and the preset tag.
    expect(within(google).getAllByText('google')).toHaveLength(2);
    expect(within(google).getByText('Server environment')).toBeVisible();
    expect(within(google).getByRole('switch', { name: 'Disable Google' })).toBeChecked();
    expect(
      within(providerRow('Acme SSO')).getByRole('switch', { name: 'Enable Acme SSO' }),
    ).not.toBeChecked();
    // OIDC rows have a Test button; the password row has none.
    expect(within(google).getByRole('button', { name: 'Test Google' })).toBeVisible();
    expect(
      within(providerRow('Acme SSO')).getByRole('button', { name: 'Test Acme SSO' }),
    ).toBeVisible();
    expect(within(providerRow('Password')).queryByRole('button', { name: /^Test/ })).toBeNull();
  });

  it('shows the password row with a switch that cannot be moved', async () => {
    await open();
    expect(
      within(providerRow('Password')).getByRole('switch', { name: 'Disable Password' }),
    ).toHaveAttribute('data-disabled');
  });

  it('turns a provider on with the revision it read as If-Match', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(screen.getByRole('switch', { name: 'Enable Acme SSO' }));
    expect(await screen.findByRole('switch', { name: 'Disable Acme SSO' })).toBeChecked();
    const [call] = writes();
    expect(call?.method).toBe('POST');
    expect(call?.url).toMatch(/\/api\/v1\/admin\/auth-providers\/[^/]+:enable$/);
    expect(call?.ifMatch).toBe('"1"');
  });

  it('turns a provider off when another way in remains', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(screen.getByRole('switch', { name: 'Disable Google' }));
    expect(await screen.findByRole('switch', { name: 'Enable Google' })).not.toBeChecked();
    expect(writes()[0]?.url).toMatch(/:disable$/);
  });

  it('refuses to turn off the last way in and says why', async () => {
    const user = userEvent.setup();
    lastWayIn();
    await open();
    await user.click(screen.getByRole('switch', { name: 'Disable Google' }));
    const note = await screen.findByRole('alert');
    expect(note).toHaveTextContent('Google stays on.');
    expect(note).toHaveTextContent('last way to sign in');
    expect(screen.getByRole('switch', { name: 'Disable Google' })).toBeChecked();
  });

  it('opens the drawer instead when a provider without a secret is turned on', async () => {
    const user = userEvent.setup();
    mockState.setup.providers = mockState.setup.providers.map((p) =>
      p.slug === 'acme-sso' ? { ...p, credential_source: 'database', has_secret: false } : p,
    );
    await open();
    expect(within(providerRow('Acme SSO')).getByText('No secret')).toBeVisible();
    await user.click(screen.getByRole('switch', { name: 'Enable Acme SSO' }));
    const drawer = await screen.findByRole('dialog', { name: 'Acme SSO' });
    expect(
      within(drawer).getByText('Add the client secret before you turn this provider on.'),
    ).toBeVisible();
    expect(writes()).toHaveLength(0);
  });

  it('shows the step-up prompt when a switch needs a fresh sign-in', async () => {
    const user = userEvent.setup();
    mockState.stepUpRequired = true;
    await open();
    await user.click(screen.getByRole('switch', { name: 'Enable Acme SSO' }));
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
    expect(screen.getByRole('link', { name: 'Sign in again' })).toHaveAttribute('href', stepUpHref);
    expect(screen.getByRole('switch', { name: 'Enable Acme SSO' })).not.toBeChecked();
  });
});

describe('Admin > Sign-in > ProviderDrawer: create', () => {
  const fill = async (
    user: ReturnType<typeof userEvent.setup>,
    drawer: HTMLElement,
    values: { name?: string; issuer?: string; client?: string; secret?: string },
  ) => {
    if (values.name !== undefined)
      await user.type(within(drawer).getByLabelText('Display name'), values.name);
    if (values.issuer !== undefined)
      await user.type(within(drawer).getByLabelText('Issuer URL'), values.issuer);
    if (values.client !== undefined)
      await user.type(within(drawer).getByLabelText('Client id'), values.client);
    if (values.secret !== undefined)
      await user.type(within(drawer).getByLabelText('Client secret'), values.secret);
  };
  const openNew = async (user: ReturnType<typeof userEvent.setup>) => {
    await open();
    await user.click(screen.getByRole('button', { name: 'Add provider' }));
    return screen.findByRole('dialog', { name: 'Add a sign-in provider' });
  };

  it('asks for a display name, an https issuer and a client id, and sends nothing until they are there', async () => {
    const user = userEvent.setup();
    const drawer = await openNew(user);
    const add = within(drawer).getByRole('button', { name: 'Add provider' });
    await user.click(add);
    expect(within(drawer).getByText('Give the provider a display name.')).toBeVisible();
    await fill(user, drawer, { name: 'Beta SSO', issuer: 'http://id.beta.example' });
    await user.click(add);
    expect(within(drawer).getByText('The issuer URL must start with https://.')).toBeVisible();
    await user.clear(within(drawer).getByLabelText('Issuer URL'));
    await fill(user, drawer, { issuer: 'https://id.beta.example' });
    await user.click(add);
    expect(within(drawer).getByText('The client id is required.')).toBeVisible();
    expect(writes()).toHaveLength(0);
  });

  it('prefills the Google preset', async () => {
    const user = userEvent.setup();
    const drawer = await openNew(user);
    await user.click(within(drawer).getByRole('button', { name: 'Google preset' }));
    expect(within(drawer).getByLabelText('Display name')).toHaveValue('Google');
    expect(within(drawer).getByLabelText('Issuer URL')).toHaveValue('https://accounts.google.com');
    expect(within(drawer).getByLabelText('Scopes')).toHaveValue('openid email profile');
    expect(within(drawer).getByRole('checkbox', { name: /Trusted for email/ })).toBeChecked();
  });

  it('creates the Google preset with preset google and the slug google', async () => {
    const user = userEvent.setup();
    mockState.setup.providers = mockState.setup.providers.filter((p) => p.slug !== 'google');
    const drawer = await openNew(user);
    await user.click(within(drawer).getByRole('button', { name: 'Google preset' }));
    await fill(user, drawer, { client: 'google-client' });
    await user.click(within(drawer).getByRole('button', { name: 'Add provider' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    const [create] = writes();
    expect(create?.url).toBe('/api/v1/admin/auth-providers');
    expect(JSON.parse(create?.body ?? '{}')).toMatchObject({
      preset: 'google',
      slug: 'google',
      display_name: 'Google',
      issuer_url: 'https://accounts.google.com',
      client_id: 'google-client',
    });
    expect(await screen.findByRole('switch', { name: 'Enable Google' })).not.toBeChecked();
  });

  it('says Google is already set up when the server answers 409 provider_exists', async () => {
    const user = userEvent.setup();
    const drawer = await openNew(user);
    await user.click(within(drawer).getByRole('button', { name: 'Google preset' }));
    await fill(user, drawer, { client: 'google-client' });
    await user.click(within(drawer).getByRole('button', { name: 'Add provider' }));
    expect(await within(drawer).findByRole('alert')).toHaveTextContent('Google is already set up.');
    expect(screen.getByRole('dialog', { name: 'Add a sign-in provider' })).toBeVisible();
  });

  it('creates a generic OIDC provider, then sets its secret, and lists it switched off', async () => {
    const user = userEvent.setup();
    const drawer = await openNew(user);
    await fill(user, drawer, {
      name: 'Beta SSO',
      issuer: 'https://id.beta.example',
      client: 'beta-client',
      secret: 'secret-value-example',
    });
    await user.click(within(drawer).getByRole('button', { name: 'Add provider' }));
    expect(await screen.findByRole('switch', { name: 'Enable Beta SSO' })).not.toBeChecked();
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    const [create, secret] = writes();
    expect(create?.url).toBe('/api/v1/admin/auth-providers');
    expect(JSON.parse(create?.body ?? '{}')).toMatchObject({
      slug: 'beta-sso',
      display_name: 'Beta SSO',
      issuer_url: 'https://id.beta.example',
      client_id: 'beta-client',
      scopes: ['openid', 'email', 'profile'],
      trusted_for_email: false,
      display_order: 4,
    });
    expect(secret?.url).toMatch(/:setSecret$/);
    expect(secret?.ifMatch).toBe('"1"');
    expect(JSON.parse(secret?.body ?? '{}')).toEqual({ secret: 'secret-value-example' });
    expect(screen.queryByDisplayValue('secret-value-example')).toBeNull();
  });

  it('shows the step-up prompt in the drawer and keeps what was typed', async () => {
    const user = userEvent.setup();
    mockState.stepUpRequired = true;
    const drawer = await openNew(user);
    await fill(user, drawer, {
      name: 'Beta SSO',
      issuer: 'https://id.beta.example',
      client: 'beta-client',
    });
    await user.click(within(drawer).getByRole('button', { name: 'Add provider' }));
    expect(await within(drawer).findByText("Confirm it's you")).toBeVisible();
    expect(within(drawer).getByLabelText('Display name')).toHaveValue('Beta SSO');
  });
});

describe('Admin > Sign-in > ProviderDrawer: edit', () => {
  const asDatabase = (secret: boolean) => {
    mockState.setup.providers = mockState.setup.providers.map((p) =>
      p.slug === 'acme-sso' ? { ...p, credential_source: 'database', has_secret: secret } : p,
    );
  };

  it('edits a provider with the revision it read and leaves the issuer alone', async () => {
    const user = userEvent.setup();
    asDatabase(true);
    await open();
    await user.click(screen.getByRole('button', { name: 'Acme SSO' }));
    const drawer = await screen.findByRole('dialog', { name: 'Acme SSO' });
    expect(within(drawer).getByLabelText('Client id')).toHaveValue('client-id.example');
    expect(within(drawer).getByLabelText('Issuer URL')).toBeDisabled();
    const name = within(drawer).getByLabelText('Display name');
    await user.clear(name);
    await user.type(name, 'Acme Single Sign-On');
    await user.click(within(drawer).getByRole('button', { name: 'Save changes' }));
    expect(await screen.findByText('Acme Single Sign-On')).toBeVisible();
    const [patch] = writes();
    expect(patch?.method).toBe('PATCH');
    expect(patch?.ifMatch).toBe('"1"');
    const body = JSON.parse(patch?.body ?? '{}') as Record<string, unknown>;
    expect(body['display_name']).toBe('Acme Single Sign-On');
    expect(body).not.toHaveProperty('issuer_url');
    expect(writes()).toHaveLength(1);
  });

  it('shows "Secret set" from has_secret, never the secret, and replaces it write-only', async () => {
    const user = userEvent.setup();
    asDatabase(true);
    await open();
    await user.click(screen.getByRole('button', { name: 'Acme SSO' }));
    const drawer = await screen.findByRole('dialog', { name: 'Acme SSO' });
    expect(within(drawer).getByText('Secret set')).toBeVisible();
    expect(within(drawer).queryByLabelText('Client secret')).toBeNull();
    await user.click(within(drawer).getByRole('button', { name: 'Replace secret' }));
    const field = within(drawer).getByLabelText('Client secret');
    expect(field).toHaveAttribute('type', 'password');
    expect(field).toHaveValue('');
    await user.type(field, 'rotated-secret-example');
    await user.click(within(drawer).getByRole('button', { name: 'Save changes' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(writes()).toHaveLength(1);
    const [call] = writes();
    expect(call?.url).toMatch(/:setSecret$/);
    expect(call?.ifMatch).toBe('"1"');
    expect(JSON.parse(call?.body ?? '{}')).toEqual({ secret: 'rotated-secret-example' });
  });

  it('shows credentials from the environment read-only, with only the order to change', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(screen.getByRole('button', { name: 'Google' }));
    const drawer = await screen.findByRole('dialog', { name: 'Google' });
    expect(within(drawer).getByText('Secret set')).toBeVisible();
    expect(within(drawer).getByText('Comes from the server environment.')).toBeVisible();
    expect(within(drawer).queryByRole('button', { name: 'Replace secret' })).toBeNull();
    for (const label of ['Display name', 'Client id', 'Scopes']) {
      expect(within(drawer).getByLabelText(label)).toBeDisabled();
    }
    expect(within(drawer).getByRole('checkbox', { name: /Trusted for email/ })).toBeDisabled();
    const order = within(drawer).getByLabelText('Display order');
    await user.clear(order);
    await user.type(order, '5');
    await user.click(within(drawer).getByRole('button', { name: 'Save changes' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(JSON.parse(writes()[0]?.body ?? '{}')).toEqual({ display_order: 5 });
  });
});

describe('Admin > Sign-in > SignupPolicyCard', () => {
  const card = () => screen.getByRole('region', { name: 'Sign-up' });
  const mode = (name: string) => within(card()).getByRole('button', { name });

  it('shows the saved mode and keeps Save off until something changed', async () => {
    await open();
    expect(mode('Invite only')).toHaveAttribute('aria-pressed', 'true');
    expect(within(card()).getByRole('button', { name: 'Save sign-up' })).toBeDisabled();
  });

  it('saves a mode with the revision it read as If-Match, and the next save uses the new one', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(mode('Closed'));
    await user.click(within(card()).getByRole('button', { name: 'Save sign-up' }));
    await waitFor(() => {
      expect(within(card()).getByRole('button', { name: 'Save sign-up' })).toBeDisabled();
    });
    expect(mode('Closed')).toHaveAttribute('aria-pressed', 'true');
    expect(writes()[0]?.method).toBe('PATCH');
    expect(writes()[0]?.url).toBe('/api/v1/admin/signup');
    expect(writes()[0]?.ifMatch).toBe('"1"');
    expect(JSON.parse(writes()[0]?.body ?? '{}')).toEqual({ mode: 'closed' });
    await user.click(mode('Invite only'));
    await user.click(within(card()).getByRole('button', { name: 'Save sign-up' }));
    await waitFor(() => {
      expect(writes()).toHaveLength(2);
    });
    expect(writes()[1]?.ifMatch).toBe('"2"');
  });

  it('blocks Company domain without a domain, then saves the mode with its domains', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(mode('Company domain'));
    expect(within(card()).getByText('No domain yet: nobody can sign up.')).toBeVisible();
    expect(within(card()).getByRole('button', { name: 'Save sign-up' })).toBeDisabled();
    await user.type(within(card()).getByLabelText('Allowed email domains'), 'partner.example');
    await user.click(within(card()).getByRole('button', { name: 'Add domain' }));
    expect(within(card()).getByText('partner.example')).toBeVisible();
    await user.click(within(card()).getByRole('button', { name: 'Save sign-up' }));
    await waitFor(() => {
      expect(writes()).toHaveLength(1);
    });
    expect(JSON.parse(writes()[0]?.body ?? '{}')).toEqual({
      mode: 'domain',
      domains: ['partner.example'],
      domain_role: 'member',
    });
  });

  it('refuses a domain that is not a host name', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(mode('Company domain'));
    const input = within(card()).getByLabelText('Allowed email domains');
    await user.type(input, 'not a domain');
    await user.click(within(card()).getByRole('button', { name: 'Add domain' }));
    expect(input).toHaveAttribute('aria-invalid', 'true');
    expect(within(card()).getByRole('button', { name: 'Save sign-up' })).toBeDisabled();
  });

  it('shows verification_unavailable as the reason and leaves the mode as it was', async () => {
    const user = userEvent.setup();
    mockState.setup.signup = { ...mockState.setup.signup, verification_available: false };
    await open();
    await user.click(mode('Approval'));
    await user.click(within(card()).getByRole('button', { name: 'Save sign-up' }));
    const note = await within(card()).findByRole('alert');
    expect(note).toHaveTextContent('This mode needs a verified email address.');
    expect(mode('Invite only')).toHaveAttribute('aria-pressed', 'true');
  });

  it('answers a stale revision (412 version_conflict) by reading the policy again', async () => {
    const user = userEvent.setup();
    await open();
    mockState.setup.signup = { ...mockState.setup.signup, mode: 'closed', revision: 2 };
    await user.click(mode('Approval'));
    await user.click(within(card()).getByRole('button', { name: 'Save sign-up' }));
    expect(await within(card()).findByRole('alert')).toHaveTextContent('changed elsewhere');
    await waitFor(() => {
      expect(mode('Closed')).toHaveAttribute('aria-pressed', 'true');
    });
    expect(reads('/admin/signup')).toHaveLength(2);
  });

  it('shows the step-up prompt when the change needs a fresh sign-in', async () => {
    const user = userEvent.setup();
    mockState.stepUpRequired = true;
    await open();
    await user.click(mode('Closed'));
    await user.click(within(card()).getByRole('button', { name: 'Save sign-up' }));
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
  });
});

describe('Admin > Sign-in > RequestsQueue', () => {
  const queue = () => screen.getByRole('region', { name: 'Requests' });
  const JONAS = 'jonas.weber@wrapt.example';

  it('lists the waiting requests with email, role and age, and the decided ones with names', async () => {
    await open();
    expect(await within(queue()).findByText(JONAS)).toBeVisible();
    expect(queue()).toHaveTextContent('3 waiting');
    expect(within(queue()).getByText('amira.khan@wrapt.example')).toBeVisible();
    // The decided history is two more lists (approved, denied), read after the waiting one: wait
    // for each row instead of assuming it came with the waiting requests.
    expect(await within(queue()).findByText('zoe.lang@wrapt.example')).toBeVisible();
    expect(await within(queue()).findByText('Denied')).toBeVisible();
    expect(await within(queue()).findByText('Approved')).toBeVisible();
    // The decider is shown by name, never by id.
    expect((await within(queue()).findAllByText('Maya Lind')).length).toBeGreaterThan(0);
    expect(queue()).not.toHaveTextContent('0192f3a0');
  });

  it('approves with the chosen role', async () => {
    const user = userEvent.setup();
    await open();
    await within(queue()).findByText(JONAS);
    await user.click(within(queue()).getByRole('combobox', { name: `Role for ${JONAS}` }));
    await user.click(await screen.findByRole('option', { name: 'Guest' }));
    await user.click(within(queue()).getByRole('button', { name: `Approve ${JONAS}` }));
    await waitFor(() => {
      expect(queue()).toHaveTextContent('2 waiting');
    });
    const [call] = writes();
    expect(call?.url).toMatch(/\/signup-requests\/[^/]+:approve$/);
    expect(JSON.parse(call?.body ?? '{}')).toEqual({ role: 'guest' });
    expect(within(queue()).queryByRole('button', { name: `Approve ${JONAS}` })).toBeNull();
  });

  it('denies only after a confirmation, and Cancel sends nothing', async () => {
    const user = userEvent.setup();
    await open();
    await within(queue()).findByText(JONAS);
    await user.click(within(queue()).getByRole('button', { name: `Deny ${JONAS}` }));
    expect(within(queue()).getByText('Deny this request?')).toBeVisible();
    await user.click(within(queue()).getByRole('button', { name: 'Cancel' }));
    expect(within(queue()).queryByText('Deny this request?')).toBeNull();
    expect(writes()).toHaveLength(0);
    await user.click(within(queue()).getByRole('button', { name: `Deny ${JONAS}` }));
    await user.click(within(queue()).getByRole('button', { name: 'Deny' }));
    await waitFor(() => {
      expect(queue()).toHaveTextContent('2 waiting');
    });
    expect(writes()[0]?.url).toMatch(/:deny$/);
  });

  it('says nobody has asked when there is nothing at all', async () => {
    mockState.account.signupRequests = [];
    await open();
    expect(await within(queue()).findByText('No one has asked for access.')).toBeVisible();
  });

  it('says nothing is waiting while the history stays', async () => {
    mockState.account.signupRequests = mockState.account.signupRequests.filter(
      (r) => r.status !== 'pending',
    );
    await open();
    expect(
      await within(queue()).findByText('Nothing waiting. New requests appear here.'),
    ).toBeVisible();
    // The history lists are separate reads and may land after the empty-waiting line.
    expect(await within(queue()).findByText('zoe.lang@wrapt.example')).toBeVisible();
  });

  const manyPending = (count: number): SignupRequestView[] =>
    Array.from({ length: count }, (_, i) => ({
      id: `0195f000-0000-7000-8002-${String(100 + i).padStart(12, '0')}`,
      email: `person${String(i).padStart(3, '0')}@wrapt.example`,
      status: 'pending',
      role: null,
      source: 'mail',
      requested_at: new Date(Date.UTC(2026, 9, 21, 12, 0, 0) - i * 60_000).toISOString(),
      confirmed_at: null,
      decided_at: null,
      decided_by: null,
      user_id: null,
    }));

  it('follows next_cursor for the waiting requests with Load more', async () => {
    const user = userEvent.setup();
    mockState.account.signupRequests = manyPending(52);
    await open();
    const table = await within(queue()).findByRole('table', { name: 'Waiting requests' });
    expect(within(table).getAllByRole('row')).toHaveLength(51);
    expect(within(queue()).queryByText('person051@wrapt.example')).toBeNull();
    expect(queue()).not.toHaveTextContent('Nothing waiting');
    await user.click(within(queue()).getByRole('button', { name: 'Load more' }));
    expect(await within(queue()).findByText('person051@wrapt.example')).toBeVisible();
    expect(within(table).getAllByRole('row')).toHaveLength(53);
    expect(queue()).toHaveTextContent('52 waiting');
    expect(within(queue()).queryByRole('button', { name: 'Load more' })).toBeNull();
  });

  it('asks for the waiting requests with status=pending', async () => {
    await open();
    await within(queue()).findByText(JONAS);
    const statuses = sent
      .filter((r) => r.method === 'GET' && r.url.endsWith('/admin/signup-requests'))
      .map((r) => r.status);
    expect(statuses).toContain('pending');
    expect(statuses).not.toContain(null);
  });

  it('shows an older pending request even when decided ones are newer', async () => {
    const [older] = manyPending(1);
    if (older === undefined) throw new Error('no fixture');
    mockState.account.signupRequests = [
      { ...older, requested_at: '2026-01-01T00:00:00Z' },
      ...manyPending(60).map((r, i): SignupRequestView => ({
        ...r,
        id: `0195f000-0000-7000-8002-${String(500 + i).padStart(12, '0')}`,
        email: null,
        status: 'denied',
        decided_at: '2026-10-21T00:00:00Z',
      })),
    ];
    await open();
    expect(await within(queue()).findByText('person000@wrapt.example')).toBeVisible();
    expect(queue()).not.toHaveTextContent('Nothing waiting');
  });

  it('reads the users again after an approval so the approved person has a name', async () => {
    const user = userEvent.setup();
    await open();
    await within(queue()).findByText(JONAS);
    const before = reads('/admin/users').length;
    await user.click(within(queue()).getByRole('button', { name: `Approve ${JONAS}` }));
    await waitFor(() => {
      expect(queue()).toHaveTextContent('2 waiting');
    });
    await waitFor(() => {
      expect(reads('/admin/users').length).toBeGreaterThan(before);
    });
  });

  it('shows "Not available" when the server hides the queue (a 404)', async () => {
    server.use(http.get('/api/v1/admin/signup-requests', () => problem(404, 'not_found')));
    await open();
    expect(await within(queue()).findByText('Not available')).toBeVisible();
  });

  it('shows the step-up prompt when a decision needs a fresh sign-in', async () => {
    const user = userEvent.setup();
    mockState.stepUpRequired = true;
    await open();
    await within(queue()).findByText(JONAS);
    await user.click(within(queue()).getByRole('button', { name: `Approve ${JONAS}` }));
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
    expect(queue()).toHaveTextContent('3 waiting');
  });
});

describe('Admin > Sign-in: Test a provider (OS6g-3)', () => {
  const TEST_PATH = '/api/v1/admin/auth-providers:test';
  const tests = () => sent.filter((r) => r.url === TEST_PATH);
  const sentBody = () => JSON.parse(tests()[0]?.body ?? '{}') as Record<string, unknown>;
  const CHECKS = [
    'Discovery document',
    'Issuer matches',
    'Authorization and token endpoints',
    'Signing keys',
  ];

  it('sends no test request when the page loads or a drawer opens', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(screen.getByRole('button', { name: 'Acme SSO' }));
    await screen.findByRole('dialog', { name: 'Acme SSO' });
    expect(tests()).toHaveLength(0);
  });

  it('opens the drawer with the result when a row Test is pressed, sending the provider id', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(
      within(providerRow('Acme SSO')).getByRole('button', { name: 'Test Acme SSO' }),
    );
    const drawer = await screen.findByRole('dialog', { name: 'Acme SSO' });
    expect(await within(drawer).findByText('All checks passed')).toBeVisible();
    for (const label of CHECKS) expect(within(drawer).getByText(label)).toBeVisible();
    expect(tests()).toHaveLength(1);
    const acme = mockState.setup.providers.find((p) => p.slug === 'acme-sso');
    expect(sentBody()).toEqual({ provider_id: acme?.id });
    expect(within(drawer).getByText(/\/auth\/oidc\/acme-sso\/callback$/)).toBeVisible();
    expect(within(drawer).getByText(/never sends the client secret/)).toBeVisible();
    expect(JSON.stringify(sentBody())).not.toMatch(/secret/i);
  });

  it('tests the configured Google row by its provider id', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(within(providerRow('Google')).getByRole('button', { name: 'Test Google' }));
    const drawer = await screen.findByRole('dialog', { name: 'Google' });
    expect(await within(drawer).findByText('All checks passed')).toBeVisible();
    const google = mockState.setup.providers.find((p) => p.slug === 'google');
    expect(sentBody()).toEqual({ provider_id: google?.id });
  });

  it('tests an existing provider from its drawer and shows a failed check with its reason', async () => {
    const user = userEvent.setup();
    mockState.setup.providers = mockState.setup.providers.map((p) =>
      p.slug === 'acme-sso' ? { ...p, issuer_url: 'https://sso.acme.invalid' } : p,
    );
    await open();
    await user.click(screen.getByRole('button', { name: 'Acme SSO' }));
    const drawer = await screen.findByRole('dialog', { name: 'Acme SSO' });
    await user.click(within(drawer).getByRole('button', { name: 'Test' }));
    expect(await within(drawer).findByText('A check failed')).toBeVisible();
    expect(within(drawer).getByText('The address could not be reached.')).toBeVisible();
    // The three checks after the failed one did not run.
    expect(within(drawer).getAllByText('Not run')).toHaveLength(3);
    // The redirect address is still worth showing.
    expect(within(drawer).getByText(/\/auth\/oidc\/acme-sso\/callback$/)).toBeVisible();
  });

  it('tests a draft with the issuer and the slug the drawer would create, and sends no secret', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(screen.getByRole('button', { name: 'Add provider' }));
    const drawer = await screen.findByRole('dialog', { name: 'Add a sign-in provider' });
    await user.type(within(drawer).getByLabelText('Display name'), 'Beta SSO');
    await user.type(within(drawer).getByLabelText('Issuer URL'), 'https://id.beta.example');
    await user.type(within(drawer).getByLabelText('Client secret'), 'secret-value-example');
    await user.click(within(drawer).getByRole('button', { name: 'Test' }));
    expect(await within(drawer).findByText('All checks passed')).toBeVisible();
    expect(sentBody()).toEqual({ issuer_url: 'https://id.beta.example', slug: 'beta-sso' });
    expect(tests()[0]?.body).not.toContain('secret-value-example');
    expect(within(drawer).getByText(/\/auth\/oidc\/beta-sso\/callback$/)).toBeVisible();
    // Testing creates nothing.
    expect(writes().filter((w) => w.url !== TEST_PATH)).toHaveLength(0);
  });

  it('asks for a valid issuer before it tests a draft, without a request', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(screen.getByRole('button', { name: 'Add provider' }));
    const drawer = await screen.findByRole('dialog', { name: 'Add a sign-in provider' });
    await user.click(within(drawer).getByRole('button', { name: 'Test' }));
    expect(within(drawer).getByText('The issuer URL must start with https://.')).toBeVisible();
    expect(tests()).toHaveLength(0);
  });

  it('offers Test only for OIDC providers, in the table and in the drawer', async () => {
    const user = userEvent.setup();
    const acme = mockState.setup.providers.find((p) => p.slug === 'acme-sso');
    if (!acme) throw new Error('no acme');
    mockState.setup.providers = [
      ...mockState.setup.providers,
      { ...acme, id: 'p-passkey', slug: 'passkey', kind: 'passkey', display_name: 'Passkeys' },
      { ...acme, id: 'p-link', slug: 'email-link', kind: 'magic_link', display_name: 'Email link' },
    ];
    await open();
    expect(within(providerRow('Passkeys')).queryByRole('button', { name: /^Test/ })).toBeNull();
    expect(within(providerRow('Email link')).queryByRole('button', { name: /^Test/ })).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Passkeys' }));
    const drawer = await screen.findByRole('dialog', { name: 'Passkeys' });
    expect(within(drawer).queryByRole('button', { name: 'Test' })).toBeNull();
  });

  it('drops the result when the draft issuer, name or preset changes', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(screen.getByRole('button', { name: 'Add provider' }));
    const drawer = await screen.findByRole('dialog', { name: 'Add a sign-in provider' });
    await user.type(within(drawer).getByLabelText('Display name'), 'Beta SSO');
    await user.type(within(drawer).getByLabelText('Issuer URL'), 'https://id.beta.example');
    await user.click(within(drawer).getByRole('button', { name: 'Test' }));
    expect(await within(drawer).findByText('All checks passed')).toBeVisible();
    await user.type(within(drawer).getByLabelText('Issuer URL'), '/x');
    expect(within(drawer).queryByText('All checks passed')).toBeNull();
    expect(within(drawer).queryByText(/\/auth\/oidc\/beta-sso\/callback$/)).toBeNull();

    await user.click(within(drawer).getByRole('button', { name: 'Test' }));
    expect(await within(drawer).findByText('All checks passed')).toBeVisible();
    await user.type(within(drawer).getByLabelText('Display name'), '2');
    expect(within(drawer).queryByText('All checks passed')).toBeNull();
  });

  it('ignores a response that arrives after the draft changed', async () => {
    const user = userEvent.setup();
    let release: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.post('/api/v1/admin/auth-providers\\:test', async () => {
        await gate;
        return HttpResponse.json({
          ok: true,
          issuer_url: 'https://id.beta.example',
          redirect_uri: null,
          checks: [
            { id: 'discovery', status: 'pass' },
            { id: 'issuer', status: 'pass' },
            { id: 'endpoints', status: 'pass' },
            { id: 'jwks', status: 'pass' },
          ],
        });
      }),
    );
    await open();
    await user.click(screen.getByRole('button', { name: 'Add provider' }));
    const drawer = await screen.findByRole('dialog', { name: 'Add a sign-in provider' });
    await user.type(within(drawer).getByLabelText('Display name'), 'Beta SSO');
    await user.type(within(drawer).getByLabelText('Issuer URL'), 'https://id.beta.example');
    await user.click(within(drawer).getByRole('button', { name: 'Test' }));
    await waitFor(() => {
      expect(tests()).toHaveLength(1);
    });
    await user.type(within(drawer).getByLabelText('Issuer URL'), '/x');
    release();
    await waitFor(() => {
      expect(within(drawer).getByRole('button', { name: 'Test' })).toBeEnabled();
    });
    expect(within(drawer).queryByText('All checks passed')).toBeNull();
  });

  it('copies the redirect URI', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(
      within(providerRow('Acme SSO')).getByRole('button', { name: 'Test Acme SSO' }),
    );
    const drawer = await screen.findByRole('dialog', { name: 'Acme SSO' });
    await within(drawer).findByText('All checks passed');
    await user.click(within(drawer).getByRole('button', { name: 'Copy' }));
    expect(await navigator.clipboard.readText()).toMatch(/\/auth\/oidc\/acme-sso\/callback$/);
  });

  it('says what each closed code means, and falls back for an unknown one', async () => {
    const user = userEvent.setup();
    const answer = (code: string) =>
      HttpResponse.json({
        ok: false,
        issuer_url: 'https://sso.acme.example',
        redirect_uri: null,
        checks: [
          { id: 'discovery', status: 'pass' },
          { id: 'issuer', status: 'fail', code },
          { id: 'endpoints', status: 'skipped' },
          { id: 'jwks', status: 'skipped' },
        ],
      });
    server.use(http.post('/api/v1/admin/auth-providers\\:test', () => answer('issuer_mismatch')));
    await open();
    await user.click(
      within(providerRow('Acme SSO')).getByRole('button', { name: 'Test Acme SSO' }),
    );
    const drawer = await screen.findByRole('dialog', { name: 'Acme SSO' });
    expect(
      await within(drawer).findByText(
        'The document names a different issuer than the one configured.',
      ),
    ).toBeVisible();
    // No redirect URI came back, so none is shown.
    expect(within(drawer).queryByRole('button', { name: 'Copy' })).toBeNull();
    server.use(http.post('/api/v1/admin/auth-providers\\:test', () => answer('something_new')));
    await user.click(within(drawer).getByRole('button', { name: 'Test' }));
    expect(await within(drawer).findByText('This check failed.')).toBeVisible();
  });

  it('shows the step-up prompt when the server wants a recent sign-in', async () => {
    const user = userEvent.setup();
    mockState.stepUpRequired = true;
    await open();
    await user.click(
      within(providerRow('Acme SSO')).getByRole('button', { name: 'Test Acme SSO' }),
    );
    const drawer = await screen.findByRole('dialog', { name: 'Acme SSO' });
    expect(await within(drawer).findByText("Confirm it's you")).toBeVisible();
    expect(within(drawer).queryByText('All checks passed')).toBeNull();
  });

  it('shows a refusal inline when the provider is gone or the issuer is refused', async () => {
    const user = userEvent.setup();
    server.use(http.post('/api/v1/admin/auth-providers\\:test', () => problem(404, 'not_found')));
    await open();
    await user.click(
      within(providerRow('Acme SSO')).getByRole('button', { name: 'Test Acme SSO' }),
    );
    const drawer = await screen.findByRole('dialog', { name: 'Acme SSO' });
    expect(await within(drawer).findByRole('alert')).toBeVisible();
    expect(within(drawer).queryByText('All checks passed')).toBeNull();
    server.use(
      http.post('/api/v1/admin/auth-providers\\:test', () => problem(422, 'validation_failed')),
    );
    await user.click(within(drawer).getByRole('button', { name: 'Test' }));
    await waitFor(() => {
      expect(tests()).toHaveLength(2);
    });
    expect(await within(drawer).findByRole('alert')).toBeVisible();
  });
});
