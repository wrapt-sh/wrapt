import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { runAxe } from '@/test/axe';
import { AppSetup } from './AppSetup';
import { fakeHost, options, refuse, server, setup, step, tool, type FakeHost } from './fake-host';
import type { AppHost, ConnectResult, StartOptions } from './host';

const OPENAI_KEY = ['sk-proj', 'fictional'.repeat(5)].join('-');

function show(host: FakeHost, search = '') {
  return render(<AppSetup host={host} search={search} />);
}
const on = (change: Partial<StartOptions>): Partial<AppHost> => ({
  startOptions: () => Promise.resolve(options(change)),
});
const title = (name: string | RegExp) => screen.findByRole('heading', { level: 1, name });
const press = async (name: string | RegExp) =>
  userEvent.click(await screen.findByRole('button', { name }));
const choose = (name: RegExp) => userEvent.click(screen.getByRole('radio', { name }));

async function toUse() {
  await title('Welcome to Wrapt');
  await choose(/Set up a new Wrapt/);
  await press('Continue');
  await title('How will you use Wrapt?');
}
async function toAi() {
  await toUse();
  await choose(/Just me, on this Mac/);
  await press('Continue');
  await title('What should Wrapt include?');
  await press(/^Continue/);
  await title('Connect your AI accounts');
}
const card = (name: string) => within(screen.getByRole('group', { name }));
/** The list as `title: state`. */
const list = () =>
  [...document.querySelectorAll<HTMLElement>('[data-step]')].map(
    (row) =>
      `${row.querySelector('span:nth-of-type(2)')?.textContent ?? ''}: ${row.dataset['state'] ?? ''}`,
  );

describe('the questions in the app', () => {
  it("are the browser's: nothing starts before Set up Wrapt, which hands the answers over", async () => {
    const host = fakeHost();
    show(host);
    await toAi();
    await press('Connect Claude Code');
    expect(await card('Claude Code').findByText('Connected')).toBeVisible();
    expect(host.calls).toEqual(['connect claude']);
    host.now = server({ state: 'starting', progress: [], setup: setup([], { loaded: false }) });
    await press('Set up Wrapt');
    await title('Setting up Wrapt on this Mac');
    expect(host.calls).toEqual(['connect claude', 'begin ["tasks","boards","notes"] []']);
  });

  it('says what agents may do beside the button that accepts it', async () => {
    show(fakeHost());
    await toUse();
    await choose(/Just me, on this Mac/);
    expect(
      screen.getByText(
        'Agents work in folders on this Mac as you: they can read and change what your account can.',
      ),
    ).toBeVisible();
  });

  it('cannot set up another computer yet: it says so, and offers this one or joining', async () => {
    show(fakeHost());
    await toUse();
    await choose(/My team/);
    await press('Continue');
    await title('Where Wrapt runs');
    expect(screen.getByText('This app cannot set up another computer yet.')).toBeVisible();
    // Without a domain name the command makes a Wrapt that only that computer can open.
    expect(screen.getByText('wrapt server up --domain wrapt.example.com')).toBeVisible();
    expect(screen.getByText(/a domain name that points to that computer/)).toBeVisible();
    await press('Join it');
    await title("Join your team's Wrapt");
    await press('Back');
    await title('Welcome to Wrapt');
  });

  it('on Windows "Just me, on this PC" is off and the rest leads to joining', async () => {
    show(fakeHost(on({ platform: 'windows', word: 'this PC', local_card: 'windows_off' })));
    await toUse();
    const solo = screen.getByRole('radio', { name: /Just me, on this PC/ });
    expect(solo).toBeDisabled();
    expect(within(solo).getByText('Not on Windows yet')).toBeVisible();
    await choose(/Just me, always on/);
    await press('Continue');
    await title('Where Wrapt runs');
    expect(screen.queryByRole('button', { name: /Just me, on this PC/ })).toBeNull();
    await press('Join it');
    await title("Join your team's Wrapt");
  });

  it('opens the Wrapt that is here already instead of asking again', async () => {
    const host = fakeHost(on({ local_card: 'open', local_id: 'abc' }));
    show(host);
    await title('Welcome to Wrapt');
    await choose(/Open Wrapt on this Mac/);
    await press('Open');
    expect(host.calls).toEqual(['openLocal "abc"']);
  });

  it('keeps the way to lend this computer to a team', async () => {
    const host = fakeHost();
    show(host);
    await press('Use this Mac as a runner');
    expect(host.calls).toEqual(['runnerPage']);
  });

  it('goes back to the AI accounts with the reason when the app refuses to start', async () => {
    const host = fakeHost({
      begin: () => refuse('Wrapt is already being set up on this computer'),
    });
    show(host);
    await toAi();
    await press('Set up Wrapt');
    expect(await screen.findByText('Wrapt is already being set up on this computer')).toBeVisible();
    await title('Connect your AI accounts');
  });

  it('says why it cannot open and tries again', async () => {
    let fails = true;
    const host = fakeHost({
      startOptions: () => (fails ? refuse('Something is wrong') : Promise.resolve(options())),
    });
    show(host);
    await title('Wrapt could not be opened');
    fails = false;
    await press('Try again');
    await title('Welcome to Wrapt');
  });
});

describe('the AI accounts in the app', () => {
  it('shows what is on this Mac, its versions, and what each Connect does', async () => {
    show(
      fakeHost({
        tools: () =>
          Promise.resolve({
            word: 'this Mac',
            tools: [
              tool('claude'),
              tool('codex', { found: false, version: null }),
              tool('opencode'),
            ],
          }),
      }),
    );
    await toAi();
    expect(card('Claude Code').getByText('Found on this Mac')).toBeVisible();
    expect(
      card('Claude Code').getByText('Version 2.1.4. Signs in through your browser'),
    ).toBeVisible();
    expect(card('Codex').getByText('Not on this Mac')).toBeVisible();
    expect(card('Codex').queryByRole('button')).toBeNull();
    expect(
      card('OpenCode').getByText('Version 2.1.4. Copies the API keys OpenCode has'),
    ).toBeVisible();
    expect(document.querySelector('input')).toBeNull();
    expect(await runAxe(document.body)).toEqual([]);
  });

  it('one connects at a time, can be cancelled, and setup waits for it', async () => {
    let answer: (result: ConnectResult) => void = () => undefined;
    const host = fakeHost({
      connect: () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    });
    show(host);
    await toAi();
    await press('Connect Claude Code');
    expect(card('Claude Code').getByText('Waiting for you')).toBeVisible();
    expect(card('Claude Code').getByText('Approve Claude Code in your browser')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Connect Codex' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Set up Wrapt' })).toBeDisabled();
    await press('Cancel Claude Code');
    expect(host.calls).toEqual(['cancelConnect']);
    act(() => {
      answer({ result: 'cancelled' });
    });
    expect(await screen.findByRole('button', { name: 'Connect Claude Code' })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Set up Wrapt' })).toBeEnabled();
  });

  it('says how a Connect failed, in the words of the tool, and tries again', async () => {
    const host = fakeHost({
      connect: () =>
        Promise.resolve({
          result: 'failed',
          code: 'no_credential',
          message: 'Codex stopped before it gave Wrapt a login.',
          detail: 'Error: login failed',
          notImported: [],
        }),
    });
    show(host);
    await toAi();
    await press('Connect Codex');
    expect(await card('Codex').findByText('Not connected')).toBeVisible();
    expect(card('Codex').getByRole('alert')).toHaveTextContent(
      'Codex stopped before it gave Wrapt a login.',
    );
    expect(card('Codex').getByText('Error: login failed')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Try Codex again' })).toBeEnabled();
  });

  it('says what OpenCode gave and what it kept', async () => {
    const host = fakeHost({
      connect: () =>
        Promise.resolve({
          result: 'connected',
          imported: ['your Anthropic API key', 'your OpenAI API key'],
          notImported: [{ name: 'GitHub Copilot', reason: 'not supported yet' }],
        }),
    });
    show(host);
    await toAi();
    await press('Connect OpenCode');
    expect(
      await card('OpenCode').findByText(
        'Anthropic API key and OpenAI API key copied, billed per use',
      ),
    ).toBeVisible();
    expect(
      card('OpenCode').getByText('Not copied: GitHub Copilot, not supported yet'),
    ).toBeVisible();
  });

  it('says when it could not look for them, and never takes a login it would lose', async () => {
    let fails = true;
    const host = fakeHost();
    const tools = host.tools;
    host.tools = () => (fails ? refuse('The app could not read this Mac.') : tools());
    show(host);
    await toAi();
    expect(screen.getByRole('alert')).toHaveTextContent('The app could not read this Mac.');
    expect(document.querySelector('input')).toBeNull();
    expect(screen.queryByRole('group', { name: 'Claude Code' })).toBeNull();
    // Setup can go on without an account, as the line says.
    expect(screen.getByRole('button', { name: 'Set up Wrapt' })).toBeEnabled();
    fails = false;
    await press('Try again');
    expect(await screen.findByRole('button', { name: 'Connect Claude Code' })).toBeEnabled();
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('says beside the field what OpenCode has that Wrapt cannot use', async () => {
    const host = fakeHost({
      connect: () =>
        Promise.resolve({
          result: 'failed',
          code: 'no_api_key',
          message: 'OpenCode has no Anthropic or OpenAI API key stored.',
          detail: null,
          notImported: [{ name: 'GitHub Copilot', reason: 'a sign-in is never copied' }],
        }),
    });
    show(host);
    await toAi();
    await press('Connect OpenCode');
    expect(
      await card('OpenCode').findByText('Not copied: GitHub Copilot, a sign-in is never copied'),
    ).toBeVisible();
    expect(document.querySelector('input')).not.toBeNull();
  });

  describe("with OpenCode's models on this Mac", () => {
    const MODELS = ['qwen3.8:27b', 'qwen4:35b-a3b', 'qwen4:latest'];
    const withModels = (localModels: string[], change: Partial<AppHost> = {}) =>
      fakeHost({
        tools: () =>
          Promise.resolve({
            word: 'this Mac',
            tools: [
              tool('claude', { found: false }),
              tool('codex', { found: false }),
              tool('opencode', { version: '2.4.6', localModels }),
            ],
          }),
        ...change,
      });

    it('is ready without a key, and says so', async () => {
      const host = withModels(MODELS);
      const { container } = show(host);
      await toAi();
      expect(card('OpenCode').getByText('Connected')).toBeVisible();
      expect(card('OpenCode').getByText('3 models on this Mac, no key needed')).toBeVisible();
      expect(document.querySelector('input')).toBeNull();
      // Agents can work: the line does not ask for an account.
      expect(screen.getByText(/Threads can run on the models on this Mac/)).toBeVisible();
      expect(await runAxe(container)).toEqual([]);
      host.now = server({ state: 'starting', setup: setup([], { loaded: false }) });
      await press('Set up Wrapt');
      await title('Setting up Wrapt on this Mac');
      expect(host.calls).toEqual(['begin ["tasks","boards","notes"] []']);
    });

    it('counts one model as one', async () => {
      show(withModels(['qwen4:latest']));
      await toAi();
      expect(card('OpenCode').getByText('1 model on this Mac, no key needed')).toBeVisible();
    });

    it('still copies its keys when asked, and stays ready when it has none', async () => {
      show(
        withModels(MODELS, {
          connect: () =>
            Promise.resolve({
              result: 'failed',
              code: 'no_api_key',
              message: 'OpenCode has no Anthropic or OpenAI API key stored.',
              detail: null,
              notImported: [{ name: 'GitHub Copilot', reason: 'a sign-in is never copied' }],
            }),
        }),
      );
      await toAi();
      await press('Copy API keys from OpenCode');
      const open = card('OpenCode');
      expect(await open.findByText(/no Anthropic or OpenAI API key stored/)).toBeVisible();
      expect(open.getByText('Connected')).toBeVisible();
      expect(open.getByText('3 models on this Mac, no key needed')).toBeVisible();
      expect(open.getByText('Not copied: GitHub Copilot, a sign-in is never copied')).toBeVisible();
      expect(document.querySelector('input')).toBeNull();
    });

    it('shows the copied keys beside its models', async () => {
      show(
        withModels(MODELS, {
          connect: () =>
            Promise.resolve({
              result: 'connected',
              imported: ['your Anthropic API key'],
              notImported: [],
            }),
        }),
      );
      await toAi();
      await press('Copy API keys from OpenCode');
      expect(
        await card('OpenCode').findByText('Anthropic API key copied, billed per use'),
      ).toBeVisible();
      expect(card('OpenCode').getByText('3 models on this Mac, no key needed')).toBeVisible();
    });
  });

  it('asks for a pasted key when OpenCode stores none, and hands it over', async () => {
    const host = fakeHost({
      connect: () =>
        Promise.resolve({
          result: 'failed',
          code: 'no_api_key',
          message: 'OpenCode has no Anthropic or OpenAI API key stored.',
          detail: null,
          notImported: [],
        }),
    });
    show(host);
    await toAi();
    await press('Connect OpenCode');
    const field = await waitFor(() => {
      const input = document.querySelector('input');
      if (input === null) throw new Error('no field yet');
      return input;
    });
    // OpenCode found no local model either: what it needs is a key, or a model on this Mac.
    expect(
      card('OpenCode').getByText(/no Anthropic or OpenAI key, and found no model on this Mac/),
    ).toBeVisible();
    await userEvent.type(field, `${OPENAI_KEY}{Enter}`);
    host.now = server({ state: 'starting', setup: setup([], { loaded: false }) });
    await press('Set up Wrapt');
    await title('Setting up Wrapt on this Mac');
    expect(host.calls).toEqual([
      `begin ["tasks","boards","notes"] [{"account":"opencode-openai","secret":"${OPENAI_KEY}"}]`,
    ]);
  });
});

describe('the list in the app', () => {
  const steps = () => [step('account'), step('worktrees'), step('ai:claude'), step('finish')];

  async function running(host: FakeHost) {
    show(host);
    // The list that runs opens by itself, as after the window was closed and opened again.
    await title(/Setting up Wrapt on this Mac|Wrapt is set up/);
  }

  it('starts with the server and goes on with the steps of the new Wrapt', async () => {
    const host = fakeHost(
      {},
      server({
        state: 'starting',
        progress: ['starting'],
        setup: setup(steps(), { loaded: false }),
      }),
    );
    await running(host);
    await waitFor(() => {
      expect(list()).toEqual([
        'Checking this Mac: running',
        'Starting Wrapt on this Mac: todo',
        'Setting up your Wrapt: todo',
        'Turning on folders for agents: todo',
        'Connecting Claude Code: todo',
        'Finishing: todo',
      ]);
    });
    host.now = server({
      state: 'starting',
      progress: ['starting', 'postgres_starting'],
      setup: setup(steps(), { loaded: false }),
    });
    await waitFor(() => {
      expect(list()[1]).toBe('Starting Wrapt on this Mac: running');
    });
    host.now = server({ state: 'ready', setup: setup(steps()) });
    await waitFor(() => {
      expect(list().slice(0, 3)).toEqual([
        'Checking this Mac: done',
        'Starting Wrapt on this Mac: done',
        'Setting up your Wrapt: running',
      ]);
    });
    expect(await runAxe(document.body)).toEqual([]);
  });

  it('says under the list why the computer cannot run it, and offers the way on', async () => {
    const host = fakeHost(
      {},
      server({
        state: 'failed',
        code: 'postgres_missing',
        setup: setup(steps(), { loaded: false }),
      }),
    );
    await running(host);
    expect(
      await screen.findByText('Wrapt needs PostgreSQL 17 on this Mac, and it is not installed.'),
    ).toBeVisible();
    expect(list()[0]).toBe('Checking this Mac: failed');
    await press('Get Postgres.app');
    await press('Try again');
    expect(host.calls).toEqual(['openOutside "postgres_download"', 'retryServer']);
  });

  it('a failed step waits for Try again, or goes on without it when it may be left out', async () => {
    const host = fakeHost(
      {},
      server({
        state: 'ready',
        setup: setup([
          step('account', 'done'),
          step('worktrees', 'failed', 'Git is not installed'),
          step('finish'),
        ]),
      }),
    );
    await running(host);
    expect(await screen.findByText('Git is not installed')).toBeVisible();
    await press('Continue without it');
    await press('Try again');
    expect(host.calls).toEqual(['decide "skip"', 'decide "retry"']);
    // A step the setup needs has no way around it.
    host.now = server({
      state: 'ready',
      setup: setup([step('account', 'failed', 'The server did not answer'), step('finish')]),
    });
    expect(await screen.findByText('The server did not answer')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Continue without it' })).toBeNull();
    await press('Show the log folder');
    expect(host.calls.at(-1)).toBe('openOutside "logs"');
  });

  it('ends with Continue, which opens the new Wrapt at its first project', async () => {
    const host = fakeHost(
      {},
      server({
        state: 'ready',
        setup: setup(
          [step('account', 'done'), step('worktrees', 'skipped'), step('finish', 'done')],
          {
            finished: true,
          },
        ),
      }),
    );
    await running(host);
    await title('Wrapt is set up on this Mac');
    expect(screen.getByText('What you left out is in Admin, for later.')).toBeVisible();
    await press('Continue');
    expect(host.calls).toEqual(['openSetUp']);
  });
});

describe('joining from the app', () => {
  it('opens an address and goes to the list', async () => {
    const host = fakeHost();
    show(host, '?at=join');
    await title("Join your team's Wrapt");
    expect(screen.getByText('Nothing is installed on this Mac.')).toBeVisible();
    await userEvent.type(screen.getByLabelText('Invite link or address'), 'work.example');
    await press('Join');
    await waitFor(() => {
      expect(host.calls).toEqual(['join work.example', 'listPage']);
    });
  });

  it('after an invite, signs in here', async () => {
    const host = fakeHost({ join: () => Promise.resolve({ kind: 'invite', id: 'xyz' }) });
    show(host, '?at=join');
    await title("Join your team's Wrapt");
    await userEvent.type(screen.getByLabelText('Invite link or address'), 'https://work.example/i');
    await press('Join');
    await title('Accept the invite in your browser');
    await press('Sign in');
    await waitFor(() => {
      expect(host.calls).toEqual(['signIn "xyz"', 'listPage']);
    });
  });

  it('shows what the app refuses under the field, and where a link led', async () => {
    const host = fakeHost({
      join: () => refuse('This is not a Wrapt address or invite link.'),
    });
    show(host, '?at=join&origin=https%3A%2F%2Fwork.example');
    await title("Join your team's Wrapt");
    expect(screen.getByLabelText('Invite link or address')).toHaveValue('https://work.example');
    expect(
      screen.getByText('A link pointed to a Wrapt that is not in your list. Nothing was loaded.'),
    ).toBeVisible();
    await press('Join');
    expect(await screen.findByText('This is not a Wrapt address or invite link.')).toBeVisible();
  });
});

describe('the Wrapt on this Mac starting later', () => {
  it('opens with one line, and says when it updates', async () => {
    const host = fakeHost({}, server({ state: 'starting', progress: ['starting'] }));
    show(host, '?at=starting');
    await title('Opening Wrapt on this Mac');
    host.now = server({ state: 'starting', progress: ['starting', 'backing_up'] });
    await title('Updating Wrapt');
    expect(list()).toEqual([
      'Saving a backup: running',
      'Updating Wrapt: todo',
      'Starting Wrapt: todo',
    ]);
  });

  it('says why it could not start, also when it never did', async () => {
    const host = fakeHost({}, server({ state: 'failed', code: 'port_in_use', port: 7300 }));
    show(host, '?at=failed');
    await title('Wrapt could not start');
    expect(
      screen.getByText(
        'Another program is using port 7300, which this Wrapt answers on. Quit that program, then try again.',
      ),
    ).toBeVisible();
    host.now = server({ state: 'stopped' });
    expect(await screen.findByText('Wrapt could not start on this Mac.')).toBeVisible();
    await press('Show the log folder');
    expect(host.calls).toEqual(['openOutside "logs"']);
  });

  it('a Wrapt that runs outside the app opens in the browser, or starts here once it stopped', async () => {
    const host = fakeHost({}, server({ state: 'failed', code: 'already_running' }));
    show(host, '?at=failed');
    await title('Wrapt could not start');
    expect(
      screen.getByText(
        'Wrapt on this Mac is already running outside this app, for example in a terminal. Open it in your browser, or stop it and try again.',
      ),
    ).toBeVisible();
    await press('Open in browser');
    await press('Try again');
    expect(host.calls).toEqual(['openOutside "in_browser"', 'retryServer']);
  });
});

it('opens a link to a provider in the system browser', async () => {
  const host = fakeHost({
    tools: () => Promise.resolve({ word: 'this Mac', tools: [tool('opencode', { found: false })] }),
  });
  show(host);
  await title('Welcome to Wrapt');
  const link = document.createElement('a');
  link.href = 'https://console.example/keys';
  link.target = '_blank';
  document.body.append(link);
  await userEvent.click(link);
  link.remove();
  expect(host.calls).toEqual(['openLink "https://console.example/keys"']);
});
