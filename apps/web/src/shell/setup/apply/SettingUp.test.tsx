import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { sessionStore } from '@/data/session';
import { runAxe } from '@/test/axe';
import { fakeLocalServer, SETUP_CODE, type FakeServerOptions } from '../local/test-server';
import {
  acknowledgeFolders,
  blankPlan,
  blankSecrets,
  withUse,
  type SetupPlan,
  type SetupSecrets,
} from '../plan/plan';
import { SettingUp, type SettingUpProps } from './SettingUp';

const PASSWORD = ['fictional', 'password', '1'].join('-');
const CLAUDE = ['sk-ant', 'oat01', 'fictional'.repeat(6)].join('-');
const ANTHROPIC = ['sk-ant', 'api03', 'fictional'.repeat(6)].join('-');
const ADMIN = 'POST /auth/setup/admin';

const solo = acknowledgeFolders(withUse(blankPlan(), 'solo'));
const team: SetupPlan = {
  ...withUse(blankPlan(), 'team'),
  account: {
    name: 'Maya Lind',
    email: 'maya.lind@wrapt.example',
    team: 'Example Co',
    viaProvider: false,
  },
  payer: 'pooled_seats',
  payerAccepted: true,
};

function show(
  plan: SetupPlan,
  options: FakeServerOptions = {},
  secrets: Partial<SetupSecrets> = {},
  props: Partial<SettingUpProps> = {},
) {
  const server = fakeLocalServer({ ...options, sessionStore });
  const go = vi.fn();
  const onContinue = vi.fn();
  const view = render(
    <SettingUp
      api={server.api}
      plan={plan}
      secrets={{ ...blankSecrets(), password: PASSWORD, ...secrets }}
      where="this server"
      onContinue={onContinue}
      go={go}
      {...props}
    />,
  );
  return { ...view, ...server, go, onContinue };
}

const done = () => screen.findByRole('heading', { name: 'Wrapt is set up on this server' });
const press = (name: string) => userEvent.click(screen.getByRole('button', { name }));
const step = (text: string) => {
  const row = screen.getByText(text).closest('li');
  if (row === null) throw new Error(`no step ${text}`);
  return row;
};

afterEach(() => {
  sessionStorage.clear();
  sessionStore.setState(sessionStore.getInitialState(), true);
});

describe('Setting up', () => {
  it('shows its steps and nothing else, then Continue', async () => {
    const { onContinue, container } = show(solo);
    expect(screen.getAllByRole('listitem').map((li) => li.textContent)).toEqual([
      'Setting up your Wrapt',
      'Turning on folders for agents',
      'Finishing',
    ]);
    expect(screen.queryByRole('button')).toBeNull();
    await done();
    expect(await runAxe(container)).toEqual([]);
    await press('Continue');
    expect(onContinue).toHaveBeenCalledOnce();
  });

  it('a required step that fails has only "Try again"', async () => {
    const { seen } = show(team, { fail: { [ADMIN]: { status: 500 } } });
    expect(await screen.findByRole('alert')).toBeVisible();
    expect(step('Setting up your Wrapt')).toHaveAttribute('data-state', 'failed');
    expect(screen.getByRole('status')).toHaveTextContent(/failed/);
    expect(screen.queryByRole('button', { name: 'Continue without it' })).toBeNull();
    await press('Try again');
    await done();
    expect(seen.filter((r) => r.key === ADMIN)).toHaveLength(2);
  });

  it('asks for the code under the step when the setup session ran out', async () => {
    const { container } = show(team, { setupSession: 'expired' });
    const field = await screen.findByRole('textbox', { name: 'Setup code' });
    expect(await runAxe(container)).toEqual([]);
    await userEvent.type(field, `https://wrapt.example/setup#token=${SETUP_CODE}{Enter}`);
    await done();
  });

  it('asks for another team name that fits, when the server refused the first', async () => {
    const { state, container } = show(
      team,
      {
        fail: {
          'PATCH /api/v1/admin/settings/system.instance_name': {
            status: 422,
            body: { status: 422, code: 'validation_failed' },
          },
        },
      },
      {},
    );
    const field = await screen.findByLabelText('Team name');
    expect(await runAxe(container)).toEqual([]);
    await userEvent.click(field);
    await userEvent.paste('a'.repeat(81));
    await press('Try again');
    expect(screen.getByText('Use at most 80 characters.')).toBeVisible();
    await userEvent.clear(field);
    await userEvent.type(field, 'Example');
    await press('Try again');
    await done();
    expect(state.name).toBe('Example');
  });

  it('asks for a login again that the provider refused, and takes only the right kind', async () => {
    const check = { anthropic: { status: 'unhealthy', last_error: 'This login was revoked.' } };
    const { seen } = show(
      team,
      { check },
      { credentials: { ...blankSecrets().credentials, claude: CLAUDE } },
    );
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('This login was revoked.');
    const field = within(step('Connecting Claude Code')).getByLabelText('Login');
    expect(field).toHaveAttribute('type', 'password');
    await userEvent.type(field, `${ANTHROPIC}{Enter}`);
    expect(field).toHaveAttribute('aria-invalid', 'true');
    const credentials = () => seen.filter((r) => r.key.endsWith('/credential'));
    expect(credentials()).toHaveLength(1);
    check.anthropic.status = 'ok';
    await userEvent.clear(field);
    await userEvent.type(field, `${CLAUDE}{Enter}`);
    await done();
    expect(document.body.innerHTML).not.toContain(CLAUDE);
  });

  it('goes on without an optional step, and says so', async () => {
    show(
      team,
      { check: { anthropic: { status: 'unhealthy' } } },
      { credentials: { ...blankSecrets().credentials, claude: CLAUDE } },
    );
    await screen.findByRole('alert');
    await press('Continue without it');
    await done();
    expect(step('Connecting Claude Code')).toHaveTextContent('Later');
    expect(screen.getByText('What you left out is in Admin, for later.')).toBeVisible();
  });

  it('asks for a login that a reload lost', async () => {
    show(team, { signedIn: true }, {}, { signedIn: true, pasted: ['claude'] });
    expect(await screen.findByRole('alert')).toHaveTextContent(/reloaded/);
    await press('Try again');
    expect(screen.getByLabelText('Login')).toHaveAttribute('aria-invalid', 'true');
  });

  it('offers to sign in when the account exists and this browser has no session', async () => {
    const { go } = show(team, { adminExists: true, setupSession: 'expired' });
    await screen.findByRole('alert');
    await press('Sign in');
    expect(go).toHaveBeenCalledWith('/login?return=%2Fsetup');
  });

  it('leaves for the provider when the account signs in with one', async () => {
    const account = { name: 'Maya Lind', email: 'maya.lind@wrapt.example', team: 'Example Co' };
    const { go, seen } = show({ ...team, account: { ...account, viaProvider: true } });
    await waitFor(() => {
      expect(go).toHaveBeenCalledWith('/auth/login/start');
    });
    expect(seen.find((r) => r.key === ADMIN)?.body).not.toHaveProperty('password');
  });

  it('says what became of every address', async () => {
    const invites = ['lena.brandt@wrapt.example', 'omar.said@wrapt.example', 'kai@wrapt.example'];
    show(
      { ...team, invites },
      {
        invited: ['kai@wrapt.example'],
        outcomes: { 'omar.said@wrapt.example': 'already_a_user' },
      },
    );
    await done();
    const links = screen.getByRole('region', { name: 'Invite links' });
    expect(within(links).getByText(/hrn_inv_lena/)).toBeVisible();
    expect(within(links).getByText('Has an account here already')).toBeVisible();
    expect(within(links).getByText('Was invited already')).toBeVisible();
    expect(within(links).queryByRole('button', { name: 'Copy all' })).toBeNull();
  });
});
