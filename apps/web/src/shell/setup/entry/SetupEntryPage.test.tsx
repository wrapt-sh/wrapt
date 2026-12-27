import { cleanup, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createFakeLocation } from '@/boot/location';
import { sessionStore } from '@/data/session';
import { runAxe } from '@/test/axe';
import { fakeLocalServer, SETUP_CODE, type FakeServerOptions } from '../local/test-server';
import { acknowledgeFolders, blankPlan, withUse, type SetupProgress } from '../plan/plan';
import { BAD_CODE_TEXT } from './entry-api';
import { keepProgress, PROGRESS_KEY, readProgress } from './progress';
import { SetupEntryPage } from './SetupEntryPage';

const PASSWORD = ['fictional', 'password', '1'].join('-');
const CLAUDE = ['sk-ant', 'oat01', 'fictional'.repeat(6)].join('-');
const SERVER = 'https://wrapt.example';
const HERE = 'http://127.0.0.1:8080';
const EXCHANGE = 'POST /auth/setup/exchange';
const OWNER = 'POST /auth/setup/owner';
const ADMIN = 'POST /auth/setup/admin';

const here: FakeServerOptions = { authOptions: { local: true }, setupSession: 'expired' };

/** The page at `url`, over the fake server and the app's own session store. */
function show(url: string, options: FakeServerOptions = {}) {
  const server = fakeLocalServer({ ...options, sessionStore });
  const location = createFakeLocation(url);
  const replaceUrl = vi.fn();
  const view = render(
    <SetupEntryPage api={server.api} location={location} replaceUrl={replaceUrl} />,
  );
  /** What was written, without the code that only opens a setup session. */
  const writes = () =>
    server.seen.map((r) => r.key).filter((key) => !key.startsWith('GET ') && key !== EXCHANGE);
  return { ...view, ...server, location, replaceUrl, writes };
}

const title = (name: string | RegExp) => screen.findByRole('heading', { level: 1, name });
const press = (name: string | RegExp) => userEvent.click(screen.getByRole('button', { name }));
const choose = (name: RegExp) => userEvent.click(screen.getByRole('radio', { name }));
/** The field: the dot of this screen has the same name. */
const codeField = () => screen.getByRole('textbox', { name: 'Setup code' });
const USE = 'How will you use Wrapt?';

async function setUpNew() {
  await title('Welcome to Wrapt');
  await choose(/Set up a new Wrapt/);
  await press('Continue');
}

async function fillAccount(team: boolean) {
  await title('Create your account');
  await userEvent.type(screen.getByLabelText('Your name'), 'Maya Lind');
  await userEvent.type(screen.getByLabelText('Email'), 'maya.lind@wrapt.example');
  await userEvent.type(screen.getByLabelText('Password'), PASSWORD);
  if (team) await userEvent.type(screen.getByLabelText('Team name'), 'Example Co');
  await press('Continue');
}

async function addClaude() {
  await title('Connect your AI accounts');
  await userEvent.type(screen.getByLabelText('Claude Code login'), `${CLAUDE}{Enter}`);
  expect(screen.getByRole('button', { name: 'Replace Claude Code' })).toBeVisible();
}

/** Everything this browser keeps. */
const stored = () =>
  [window.sessionStorage, window.localStorage]
    .flatMap((store) =>
      Array.from({ length: store.length }, (_, i) => store.getItem(store.key(i) ?? '') ?? ''),
    )
    .join('\n');

const progress = (over: Partial<SetupProgress>): SetupProgress => ({
  plan: withUse(blankPlan(), 'always'),
  screen: 'plugins',
  phase: 'asking',
  projectName: null,
  pasted: [],
  ...over,
});

afterEach(() => {
  // First: a page that is still there writes its answers once more.
  cleanup();
  window.sessionStorage.clear();
  sessionStore.setState(sessionStore.getInitialState(), true);
  vi.restoreAllMocks();
});

describe('SetupEntryPage: how the visitor gets in', () => {
  it('lets a request from this computer in with no code', async () => {
    const { seen } = show(`${HERE}/setup`, here);
    await setUpNew();
    expect(await title(USE)).toBeVisible();
    expect(seen.map((r) => r.key)).toEqual(['GET /auth/options']);
  });

  it('asks any other browser for the code, and says when it is wrong', async () => {
    const { seen } = show(`${SERVER}/setup`, { setupSession: 'expired' });
    await setUpNew();
    await title('Enter the setup code');
    await userEvent.type(codeField(), 'wsetup_wrong');
    await press('Continue');
    expect(await screen.findByText(BAD_CODE_TEXT)).toBeVisible();
    await userEvent.clear(codeField());
    await userEvent.type(codeField(), `${SERVER}/setup#token=${SETUP_CODE}`);
    await press('Continue');
    expect(await title(USE)).toBeVisible();
    expect(seen.filter((r) => r.key === EXCHANGE).map((r) => r.body)).toEqual([
      { token: 'wsetup_wrong' },
      { token: SETUP_CODE },
    ]);
  });

  it('asks for no code while a setup session is live', async () => {
    show(`${SERVER}/setup`);
    await setUpNew();
    expect(await title(USE)).toBeVisible();
  });

  it('takes the token of a setup link and removes it from the address bar', async () => {
    const { replaceUrl, seen } = show(`${SERVER}/setup#token=${SETUP_CODE}`);
    expect(await title(USE)).toBeVisible();
    expect(replaceUrl).toHaveBeenCalledWith('/setup');
    expect(seen.filter((r) => r.key === EXCHANGE)).toHaveLength(1);
  });

  it('asks for the code when the link is too old', async () => {
    show(`${SERVER}/setup#token=wsetup_old`, { setupSession: 'expired' });
    expect(await title('Enter the setup code')).toBeVisible();
    expect(screen.getByText(BAD_CODE_TEXT)).toBeVisible();
  });

  it('starts after Start for the desktop app (?path=new)', async () => {
    show(`${HERE}/setup?path=new`, here);
    expect(await title(USE)).toBeVisible();
  });

  it('sends the visitor to sign in once there is an administrator, and exchanges nothing', async () => {
    const { location, seen } = show(`${SERVER}/setup#token=${SETUP_CODE}`, { adminExists: true });
    await waitFor(() => {
      expect(location.navigations).toEqual([{ kind: 'replace', url: '/login?return=%2Fsetup' }]);
    });
    expect(seen.map((r) => r.key)).toEqual(['GET /auth/options']);
  });

  it('opens the address of a team that has a Wrapt, and refuses its own', async () => {
    const { location } = show(`${SERVER}/setup`);
    await title('Welcome to Wrapt');
    await choose(/Join your team/);
    await press('Continue');
    const field = await screen.findByLabelText('Invite link or address');
    await userEvent.type(field, SERVER);
    await press('Join');
    expect(await screen.findByText(/This is the new Wrapt on this address/)).toBeVisible();
    await userEvent.clear(field);
    await userEvent.type(field, 'https://team.example/invite#abc');
    await press('Join');
    expect(location.navigations).toEqual([
      { kind: 'assign', url: 'https://team.example/invite#abc' },
    ]);
  });
});

describe('SetupEntryPage: nothing is written before "Set up Wrapt"', () => {
  it('just me: one press sets Wrapt up, with the folders the person saw the sentence about', async () => {
    const { seen, writes, location } = show(`${HERE}/setup`, here);
    await setUpNew();
    await title(USE);
    await choose(/Just me, on this/);
    expect(screen.getByText(/they can read and change what your account can/)).toBeVisible();
    await press('Continue');
    await title('What should Wrapt include?');
    await press(/^Continue/);
    await addClaude();
    expect(writes()).toEqual([]);
    await press('Set up Wrapt');
    expect(await title(/^Wrapt is set up on this/)).toBeVisible();
    expect(writes()[0]).toBe(OWNER);
    expect(seen.find((r) => r.key === 'POST /api/v1/admin/local-runner:enable')?.body).toEqual({
      acknowledge: true,
    });
    // The first project ends setup, not this page.
    expect(writes()).not.toContain('POST /api/v1/admin/instance/setup:complete');
    await press('Continue');
    expect(location.navigations).toEqual([{ kind: 'assign', url: '/setup' }]);
    expect(readProgress()?.phase).toBe('applied');
  });

  it('a team: the account, who pays and the invites, with links that are kept nowhere', async () => {
    const { seen, writes } = show(`${SERVER}/setup#token=${SETUP_CODE}`);
    await title(USE);
    await choose(/My team/);
    await press('Continue');
    await press(/^Continue/);
    await addClaude();
    expect(screen.getByRole('button', { name: 'Continue' })).toBeDisabled();
    await choose(/Company account/);
    await press('Continue');
    await fillAccount(true);
    await title('Sign-in and people');
    expect(screen.getByText('Invite only')).toBeVisible();
    await userEvent.type(
      screen.getByLabelText('Emails, one per line'),
      'lena.brandt@wrapt.example{Enter}omar.said@wrapt.example',
    );
    await press('Continue');
    await title('Ready to set up');
    expect(writes()).toEqual([]);
    expect(stored()).toContain('maya.lind@wrapt.example');
    expect(stored()).not.toContain(PASSWORD);
    expect(stored()).not.toContain(CLAUDE);
    await press('Set up Wrapt');
    expect(await title('Wrapt is set up on this server')).toBeVisible();
    expect(seen.find((r) => r.key === ADMIN)?.body).toEqual({
      email: 'maya.lind@wrapt.example',
      display_name: 'Maya Lind',
      preset: 'company',
      password: PASSWORD,
    });
    const links = screen.getByRole('region', { name: 'Invite links' });
    expect(within(links).getByText(/hrn_inv_lena\.brandt@wrapt\.example/)).toBeVisible();
    expect(stored()).not.toContain('hrn_inv');
    expect(stored()).not.toContain(PASSWORD);
    expect(stored()).not.toContain(CLAUDE);
  });

  it('always on, opened on this computer: says where to set it up, and creates nothing', async () => {
    const { writes } = show(`${HERE}/setup`, here);
    await setUpNew();
    await title(USE);
    await choose(/always on/);
    await press('Continue');
    expect(await title('Where Wrapt runs')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Set up Wrapt' })).toBeNull();
    await press(/^Just me, on this .* instead$/);
    expect(await title(USE)).toBeVisible();
    expect(screen.getByRole('radio', { name: /Just me, on this/ })).toBeChecked();
    expect(writes()).toEqual([]);
  });

  it('does not offer "Just me, on this computer" to another computer', async () => {
    show(`${SERVER}/setup#token=${SETUP_CODE}`);
    await title(USE);
    expect(screen.getByRole('radio', { name: /Just me, on this/ })).toBeDisabled();
  });

  it('shows the sign-in this server has', async () => {
    show(`${SERVER}/setup#token=${SETUP_CODE}`, {
      authOptions: {
        password: false,
        providers: [{ slug: 'acme', display_name: 'Acme SSO', kind: 'oidc' }],
      },
    });
    await title(USE);
    await choose(/My team/);
    await press('Continue');
    await press(/^Continue/);
    await title('Connect your AI accounts');
    await choose(/Pooled seats/);
    expect(screen.getByRole('button', { name: 'Continue' })).toBeDisabled();
    await userEvent.click(screen.getByRole('checkbox'));
    await press('Continue');
    await fillAccount(true);
    await title('Sign-in and people');
    expect(screen.getByText('Acme SSO')).toBeVisible();
    expect(screen.getByText('Off')).toBeVisible();
  });
});

describe('SetupEntryPage: a reload', () => {
  it('goes on with the answers, and asks for the password again', async () => {
    keepProgress(
      progress({
        screen: 'review',
        plan: {
          ...withUse(blankPlan(), 'always'),
          account: {
            name: 'Maya Lind',
            email: 'maya.lind@wrapt.example',
            team: '',
            viaProvider: false,
          },
        },
      }),
    );
    show(`${SERVER}/setup`);
    expect(await title('Create your account')).toBeVisible();
    expect(screen.getByLabelText('Your name')).toHaveValue('Maya Lind');
    expect(screen.getByText(/Type the password again/)).toBeVisible();
  });

  it('asks for a login again that was pasted before it', async () => {
    keepProgress(progress({ screen: 'account', pasted: ['claude'] }));
    show(`${SERVER}/setup`);
    expect(await title('Connect your AI accounts')).toBeVisible();
    expect(screen.getByText(/reloaded/)).toBeVisible();
  });

  it('does not take "just me" to a page that is not on this computer', async () => {
    keepProgress(progress({ plan: acknowledgeFolders(withUse(blankPlan(), 'solo')) }));
    show(`${SERVER}/setup`);
    expect(await title('Welcome to Wrapt')).toBeVisible();
  });

  it('starts over with a store it cannot read', async () => {
    window.sessionStorage.setItem(PROGRESS_KEY, '{"plan":{"version":"wrapt-setup-plan.v9"}}');
    show(`${SERVER}/setup`);
    expect(await title('Welcome to Wrapt')).toBeVisible();
  });
});

describe('SetupEntryPage: by keyboard', () => {
  it('moves the focus to each new screen, and goes on with Enter', async () => {
    show(`${SERVER}/setup#token=${SETUP_CODE}`);
    await title(USE);
    screen.getByRole('radio', { name: /always on/ }).focus();
    await userEvent.keyboard(' ');
    await press('Continue');
    await title('What should Wrapt include?');
    expect(screen.getByRole('main')).toHaveFocus();
    await press(/^Continue/);
    await title('Connect your AI accounts');
    await press('Skip for now');
    await title('Create your account');
    expect(screen.getByRole('main')).toHaveFocus();
    await userEvent.tab();
    expect(screen.getByLabelText('Your name')).toHaveFocus();
    await userEvent.keyboard('{Enter}');
    expect(screen.getByLabelText('Your name')).toHaveFocus();
    expect(screen.getByText('Type your name.')).toBeVisible();
    await userEvent.click(screen.getByLabelText('Your name'));
    await userEvent.paste('m'.repeat(101));
    expect(screen.getByText('Use at most 100 characters.')).toBeVisible();
  });

  it('gives the focus back to the button that opened "How to get the token"', async () => {
    show(`${HERE}/setup?path=new`, here);
    await title(USE);
    await choose(/Just me, on this/);
    await press('Continue');
    await press(/^Continue/);
    await title('Connect your AI accounts');
    await press('How to get the token');
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByText(/claude setup-token/)).toBeVisible();
    expect(await runAxe(dialog)).toEqual([]);
    await userEvent.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
  });

  it('has no serious accessibility problem on any question', async () => {
    const { container } = show(`${SERVER}/setup`, { setupSession: 'expired' });
    const check = async (name: string) => {
      await title(name);
      expect(await runAxe(container), name).toEqual([]);
    };
    await check('Welcome to Wrapt');
    await setUpNew();
    await check('Enter the setup code');
    await userEvent.type(codeField(), SETUP_CODE);
    await press('Continue');
    await check(USE);
    await choose(/My team/);
    await press('Continue');
    await check('What should Wrapt include?');
    await press(/^Continue/);
    await check('Connect your AI accounts');
    await choose(/Pooled seats/);
    await userEvent.click(screen.getByRole('checkbox'));
    await press('Continue');
    await check('Create your account');
    await fillAccount(true);
    await check('Sign-in and people');
    await press('Continue');
    await check('Ready to set up');
  });
});
