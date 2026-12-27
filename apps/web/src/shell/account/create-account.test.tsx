import { onlineManager } from '@tanstack/react-query';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { setDataLayer } from '@/data/current';
import { MOCK_AUTH_KEY } from '@/mocks/auth';
import { handlers } from '@/mocks/handlers';
import { endMockSession, mockState, resetMockState } from '@/mocks/state';
import { instanceView } from '@/shell/setup/fixtures';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { maintenanceStore } from '@/shell/system/maintenance-store';

/**
 * OV1b plan D8 (task C4): while Wrapt has no account (`local-owner` scenario), the invite form,
 * the sign-up mode control and the Settings password form are refused with `409 account_required`
 * and open "Create your account". The first two repeat their action afterwards; the password form
 * does not. The Settings card shows only while `InstanceView.local_mode` is true.
 */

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
  localStorage.setItem(MOCK_AUTH_KEY, 'local-owner');
  resetMockState();
  signed = signInMock(0);
  requests.length = 0;
});
afterEach(() => {
  server.resetHandlers();
  endMockSession();
  localStorage.removeItem(MOCK_AUTH_KEY);
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
  setDataLayer(undefined);
});

type User = ReturnType<typeof userEvent.setup>;

/**
 * A no-account Wrapt that is not single-user (reached on an address other than this computer's):
 * Users and Sign-in are hidden in single-user mode (admin-menu-groups plan D6), and these forms still
 * meet `account_required` here.
 */
const notSingleUser = () => {
  server.use(
    http.get('/api/v1/admin/instance', () =>
      HttpResponse.json(
        instanceView({ setup_state: 'complete', local_mode: true, single_user: false }),
      ),
    ),
  );
};

const writes = () => requests.filter((r) => r.method !== 'GET');
const writeUrls = () => writes().map((r) => r.url);
const INVITES = '/api/v1/admin/invites';
const SIGNUP = '/api/v1/admin/signup';
const CREATE = '/api/v1/me/account:create';
const PASSPHRASE = 'a-much-longer-passphrase';

async function fill(
  user: User,
  { name = 'Maya Lind', email = 'maya.lind@wrapt.example', password = PASSPHRASE } = {},
) {
  const dialog = await screen.findByRole('dialog', { name: 'Create your account' });
  if (name !== '') await user.type(within(dialog).getByLabelText('Your name'), name);
  await user.type(within(dialog).getByLabelText('Email'), email);
  await user.type(within(dialog).getByLabelText('Password'), password);
  return dialog;
}

const submit = (user: User, dialog: HTMLElement) =>
  user.click(within(dialog).getByRole('button', { name: 'Create account' }));

describe('Create your account: the invite form', () => {
  beforeEach(notSingleUser);
  const sendInvite = async (user: User) => {
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    await user.click(await screen.findByRole('button', { name: 'Invite people' }));
    const invite = await screen.findByRole('dialog', { name: 'Invite people' });
    await user.click(within(invite).getByLabelText('Email addresses'));
    await user.paste('ada@wrapt.example');
    await user.click(within(invite).getByRole('button', { name: 'Send invites' }));
    return invite;
  };

  it('opens the dialog on account_required, creates the account and sends the invite again', async () => {
    const user = userEvent.setup();
    const invite = await sendInvite(user);
    const dialog = await fill(user);
    expect(
      within(dialog).getByText(
        'Add people or move Wrapt to a server: first create your account. You will sign in with it from then on.',
      ),
    ).toBeVisible();
    await submit(user, dialog);
    expect(await within(invite).findByText('1 of 1 invited')).toBeVisible();
    expect(writeUrls()).toEqual([INVITES, CREATE, INVITES]);
    expect(JSON.parse(writes()[1]?.body ?? '{}')).toEqual({
      email: 'maya.lind@wrapt.example',
      display_name: 'Maya Lind',
      password: PASSPHRASE,
    });
    expect(JSON.parse(writes()[2]?.body ?? '{}')).toMatchObject({ emails: ['ada@wrapt.example'] });
    // The new session's CSRF token is read from bootstrap again.
    expect(
      requests.filter((r) => r.method === 'GET' && r.url === '/api/v1/bootstrap').length,
    ).toBeGreaterThan(0);
  });

  it('Cancel sends nothing more and keeps the form, with no error line', async () => {
    const user = userEvent.setup();
    const invite = await sendInvite(user);
    const dialog = await screen.findByRole('dialog', { name: 'Create your account' });
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Create your account' })).toBeNull();
    });
    expect(writeUrls()).toEqual([INVITES]);
    expect(within(invite).getByLabelText('Email addresses')).toHaveValue('ada@wrapt.example');
    expect(within(invite).queryByText(/Couldn't send the invites/)).toBeNull();
  });
});

describe('Create your account: the sign-up mode control', () => {
  beforeEach(notSingleUser);
  it('opens the dialog on account_required and saves the mode again after the account exists', async () => {
    mockState.setup.signup = { ...mockState.setup.signup, verification_available: true };
    const user = userEvent.setup();
    await renderShell('/admin/signin', { role: 'admin', api: signed.api });
    const card = await screen.findByRole('region', { name: 'Sign-up' });
    await user.click(await within(card).findByRole('button', { name: 'Approval' }));
    await user.click(within(card).getByRole('button', { name: 'Save sign-up' }));
    const dialog = await fill(user);
    await submit(user, dialog);
    await waitFor(() => {
      expect(writeUrls()).toEqual([SIGNUP, CREATE, SIGNUP]);
    });
    expect(JSON.parse(writes()[2]?.body ?? '{}')).toEqual({ mode: 'approval' });
    expect(writes()[2]?.method).toBe('PATCH');
    await waitFor(() => {
      expect(within(card).getByRole('button', { name: 'Approval' })).toHaveAttribute(
        'aria-pressed',
        'true',
      );
    });
  });

  it('does not ask for an account to close sign-up', async () => {
    const user = userEvent.setup();
    await renderShell('/admin/signin', { role: 'admin', api: signed.api });
    const card = await screen.findByRole('region', { name: 'Sign-up' });
    await user.click(await within(card).findByRole('button', { name: 'Closed' }));
    await user.click(within(card).getByRole('button', { name: 'Save sign-up' }));
    await waitFor(() => {
      expect(within(card).getByRole('button', { name: 'Save sign-up' })).toBeDisabled();
    });
    expect(writeUrls()).toEqual([SIGNUP]);
    expect(screen.queryByRole('dialog')).toBeNull();
  });
});

describe('Settings > Profile in local mode', () => {
  it('points to Create your account instead of telling a local owner to ask an admin', async () => {
    await renderShell('/settings/profile', { role: 'admin', api: signed.api });
    const profile = await screen.findByRole('region', { name: 'Profile' });
    const link = await within(profile).findByRole('link', { name: 'Create your account' });
    expect(link).toHaveAttribute('href', '/settings/account');
    expect(within(profile).queryByText(/Google Workspace/)).toBeNull();
    expect(within(profile).queryByText(/Ask an admin/)).toBeNull();
  });

  it('keeps the Google Workspace text once there is an account', async () => {
    localStorage.setItem(MOCK_AUTH_KEY, 'all');
    await renderShell('/settings/profile', { role: 'admin', api: signed.api });
    const profile = await screen.findByRole('region', { name: 'Profile' });
    await within(profile).findByText('Maya Lind');
    expect(within(profile).getByText(/Google Workspace/)).toBeVisible();
  });
});

describe('Create your account: Settings', () => {
  const open = (role: 'admin' | 'member' = 'admin') =>
    renderShell('/settings/account', { role, api: signed.api });

  it('shows the card only while local_mode is true', async () => {
    await open();
    const card = await screen.findByRole('region', { name: 'Create your account' });
    expect(within(card).getByText('This Wrapt has no account yet')).toBeVisible();
    expect(within(card).getByText('No account, on this computer')).toBeVisible();
  });

  it('shows no card without local mode', async () => {
    localStorage.setItem(MOCK_AUTH_KEY, 'all');
    await open();
    await screen.findByRole('heading', { name: 'Sign-in methods' });
    expect(screen.queryByRole('region', { name: 'Create your account' })).toBeNull();
  });

  it('shows no card, and asks nothing, for a member', async () => {
    await open('member');
    await screen.findByRole('heading', { name: 'Sign-in methods' });
    expect(screen.queryByRole('region', { name: 'Create your account' })).toBeNull();
    expect(requests.some((r) => r.url === '/api/v1/admin/instance')).toBe(false);
  });

  it('creates the account from the card, and the card goes away', async () => {
    const user = userEvent.setup();
    await open();
    const card = await screen.findByRole('region', { name: 'Create your account' });
    await user.click(within(card).getByRole('button', { name: 'Create your account' }));
    const dialog = await fill(user);
    await submit(user, dialog);
    await waitFor(() => {
      expect(screen.queryByRole('region', { name: 'Create your account' })).toBeNull();
    });
    expect(writeUrls()).toEqual([CREATE]);
  });

  it('the password form opens the dialog on account_required and does not repeat itself', async () => {
    mockState.account.passwordSet = false;
    const user = userEvent.setup();
    await open();
    await user.type(await screen.findByLabelText('New password'), PASSPHRASE);
    await user.click(screen.getByRole('button', { name: 'Set password' }));
    const dialog = await fill(user);
    expect(writeUrls()).toEqual(['/api/v1/me/password:change']);
    await submit(user, dialog);
    await waitFor(() => {
      expect(screen.queryByRole('region', { name: 'Create your account' })).toBeNull();
    });
    expect(writeUrls()).toEqual(['/api/v1/me/password:change', CREATE]);
  });
});

describe('Create your account: the dialog', () => {
  const openDialog = async (user: User) => {
    await renderShell('/settings/account', { role: 'admin', api: signed.api });
    const card = await screen.findByRole('region', { name: 'Create your account' });
    await user.click(within(card).getByRole('button', { name: 'Create your account' }));
  };

  it('keeps Create account off until an email and a password are typed', async () => {
    const user = userEvent.setup();
    await openDialog(user);
    const dialog = await screen.findByRole('dialog', { name: 'Create your account' });
    const create = within(dialog).getByRole('button', { name: 'Create account' });
    expect(create).toBeDisabled();
    await user.type(within(dialog).getByLabelText('Email'), 'maya.lind@wrapt.example');
    expect(create).toBeDisabled();
    await user.type(within(dialog).getByLabelText('Password'), PASSPHRASE);
    expect(create).toBeEnabled();
  });

  it('sends no display_name when the name is left empty', async () => {
    const user = userEvent.setup();
    await openDialog(user);
    const dialog = await fill(user, { name: '' });
    await submit(user, dialog);
    await waitFor(() => {
      expect(writeUrls()).toEqual([CREATE]);
    });
    expect(JSON.parse(writes()[0]?.body ?? '{}')).toEqual({
      email: 'maya.lind@wrapt.example',
      password: PASSPHRASE,
    });
  });

  it('shows a 422 under the field it names: a common password', async () => {
    const user = userEvent.setup();
    await openDialog(user);
    const dialog = await fill(user, { password: 'passwordpassword' });
    await submit(user, dialog);
    expect(
      await within(dialog).findByText('That password is too common. Choose another.'),
    ).toBeVisible();
    expect(within(dialog).getByLabelText('Password')).toHaveAttribute('aria-invalid', 'true');
    expect(within(dialog).getByLabelText('Email')).not.toHaveAttribute('aria-invalid');
    expect(within(dialog).getByLabelText('Email')).toHaveValue('maya.lind@wrapt.example');
  });

  it('shows a 422 under the email field for an invalid address', async () => {
    const user = userEvent.setup();
    await openDialog(user);
    const dialog = await fill(user, { email: 'not-an-address' });
    await submit(user, dialog);
    expect(await within(dialog).findByText('Enter a valid email address.')).toBeVisible();
    expect(within(dialog).getByLabelText('Email')).toHaveAttribute('aria-invalid', 'true');
  });

  it('says the address is taken on 409 email_unavailable and keeps what was typed', async () => {
    const user = userEvent.setup();
    await openDialog(user);
    const dialog = await fill(user, { email: 'tom@wrapt.example' });
    await submit(user, dialog);
    expect(
      await within(dialog).findByText('That address is already in use. Use another one.'),
    ).toBeVisible();
    expect(within(dialog).getByLabelText('Email')).toHaveAttribute('aria-invalid', 'true');
    expect(within(dialog).getByLabelText('Your name')).toHaveValue('Maya Lind');
    // Nothing was created: one request, and the card behind the open modal is still on the page.
    // (The modal makes the page behind it inert for role queries, so the card is found by its text.)
    expect(writeUrls()).toEqual([CREATE]);
    expect(screen.getByText('No account, on this computer')).toBeInTheDocument();
  });

  it('reads the session again when the dialog is dismissed before the answer arrives', async () => {
    let release: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.post('/api/v1/me/account\\:create', async () => {
        await gate;
        mockState.setup.accountCreated = true;
        return new HttpResponse(null, { status: 204 });
      }),
    );
    const user = userEvent.setup();
    await openDialog(user);
    const dialog = await fill(user);
    await submit(user, dialog);
    await waitFor(() => {
      expect(writeUrls()).toEqual([CREATE]);
    });
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Create your account' })).toBeNull();
    });
    const bootstraps = () =>
      requests.filter((r) => r.method === 'GET' && r.url === '/api/v1/bootstrap').length;
    const before = bootstraps();
    release();
    await waitFor(() => {
      expect(bootstraps()).toBeGreaterThan(before);
    });
  });

  it('step_up_required shows the shared prompt and keeps the form; the same button sends again', async () => {
    mockState.stepUpRequired = true;
    const user = userEvent.setup();
    await openDialog(user);
    const dialog = await fill(user);
    await submit(user, dialog);
    const prompt = await within(dialog).findByRole('alert');
    expect(within(prompt).getByText("Confirm it's you")).toBeVisible();
    expect(
      within(prompt).getByRole('link', { name: 'Sign in again' }).getAttribute('href'),
    ).toContain('/auth/login?step_up=1&return=');
    expect(within(dialog).getByLabelText('Email')).toHaveValue('maya.lind@wrapt.example');
    mockState.stepUpRequired = false;
    await submit(user, dialog);
    await waitFor(() => {
      expect(screen.queryByRole('region', { name: 'Create your account' })).toBeNull();
    });
    expect(writeUrls()).toEqual([CREATE, CREATE]);
  });

  it('offline: Create account is disabled and nothing is sent', async () => {
    const user = userEvent.setup();
    await openDialog(user);
    const dialog = await fill(user);
    onlineManager.setOnline(false);
    await waitFor(() => {
      expect(within(dialog).getByRole('button', { name: 'Create account' })).toBeDisabled();
    });
    expect(writes()).toHaveLength(0);
  });
});
