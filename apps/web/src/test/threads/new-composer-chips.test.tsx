import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { clearClientState } from '@/data/session';
import { mockState } from '@/mocks/state';
import { mockThreads, seedMockOnlyCodex } from '@/mocks/threads';
import { MANAGED_LOCAL_RUNNER, RUNNER_LAST_SEEN } from '@/mocks/threads-fixtures';
import { initProjects, resetProjects } from '@/shell/projects/store';
import { mockBootstrap } from '@/shell/mocks/user';
import { open, server, setupThreadsWorld } from './harness';

/*
 * The chips and the `+` menu of the new-thread composer (threads-composer TC3, mockup `newPane`):
 * each one sets its field of the draft, and the body of `POST /threads` shows it. The box, Enter
 * and the failures are in new-composer.test.tsx. Ports the chip tests of the old dialog (runner
 * choice, skills, agents, models, sizes, channel and keep awake).
 */
setupThreadsWorld();

/** The shell's current project (isolation off: the first project of the bootstrap). */
const asProject = (slug: string, name: string): void => {
  initProjects({
    ...mockBootstrap,
    isolation: false,
    projects: [{ id: `p-${slug}`, slug, name, role: 'member', modules: [] }],
  });
};
beforeEach(() => {
  asProject('default', 'Default');
});
afterEach(async () => {
  // The draft lives for the session; a sign-out empties it (a clear hook), so each test starts clean.
  server.resetHandlers();
  await clearClientState();
  resetProjects();
});

/** "HH:MM" in the reader's time zone (the test may not import a module's code). */
const clockTime = (iso: string): string => {
  const d = new Date(iso);
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
};

const composer = () => screen.findByRole('textbox', { name: 'Message for a new thread' });
const posts = () =>
  mockThreads.writes.filter((w) => w.method === 'POST' && w.path === '/api/v1/threads');
/** Types a message and sends it with Enter; resolves with the one `POST /threads` body. */
async function sendMessage(user: ReturnType<typeof userEvent.setup>, text = 'Check the links') {
  await user.type(await composer(), `${text}{Enter}`);
  await waitFor(() => {
    expect(posts()).toHaveLength(1);
  });
  return posts()[0]?.body as Record<string, unknown>;
}
const MODEL = 'Agent, model and reasoning';
const PROJECT = 'Project and the repos it checks out';
const MACHINE = 'Where the thread runs';
const BRANCH = 'The branch the thread starts from';
const PERMISSION = 'Permission mode';
const chip = async (title: string) => {
  await composer();
  return screen.findByTitle(title);
};
/** Opens the popover of a chip; resolves with queries scoped to it. */
async function openChip(user: ReturnType<typeof userEvent.setup>, title: string, name: string) {
  await user.click(await chip(title));
  return within(await screen.findByRole('dialog', { name }));
}
const addLocal = (): void => {
  mockThreads.runnerChoice.runners.push({ ...MANAGED_LOCAL_RUNNER });
};

describe('the model chip', () => {
  it('shows the default agent and model, with one tab per agent', async () => {
    const user = userEvent.setup();
    await open('/threads');
    expect(await chip(MODEL)).toHaveTextContent('Opus 5.5');
    const pop = await openChip(user, MODEL, MODEL);
    const tabs = pop.getAllByRole('tab');
    expect(tabs.map((t) => t.getAttribute('aria-label'))).toEqual([
      'Claude Code',
      'Codex',
      'OpenCode',
    ]);
    expect(tabs[0]).toHaveAttribute('aria-selected', 'true');
    expect(tabs[0]).toHaveTextContent('Default');
    // What Claude Code itself lists (OS5b-1): four models, Opus 5.5 its default.
    expect(pop.getAllByRole('option').map((o) => o.textContent)).toEqual([
      'Opus 5.5Default',
      'Fable 5.1',
      'Sonnet 5.5',
      'Haiku 5.5',
    ]);
    expect(pop.getByRole('option', { name: /Opus 5\.5/ })).toHaveAttribute('aria-selected', 'true');
    expect(pop.queryByText(/Admins choose the models/)).toBeNull();
    expect(pop.getByRole('group', { name: 'Reasoning' })).toBeVisible();
  });

  it('opens the tab of an agent that is not enabled, and says why', async () => {
    mockThreads.codexEnabled = false;
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, MODEL, MODEL);
    // Usable agents first: Codex is last, and its tab still opens (only a started thread fixes it).
    const tabs = pop.getAllByRole('tab');
    expect(tabs.map((t) => t.getAttribute('aria-label'))).toEqual([
      'Claude Code',
      'OpenCode',
      'Codex',
    ]);
    const codex = pop.getByRole('tab', { name: 'Codex' });
    expect(codex).toBeEnabled();
    await user.click(codex);
    expect(codex).toHaveAttribute('aria-selected', 'true');
    expect(pop.getByText('Could not load models for Codex.')).toBeVisible();
    expect(pop.getByRole('link', { name: 'Not enabled' })).toHaveAttribute(
      'href',
      '/admin/threads.settings',
    );
    expect(pop.getByText('An administrator has turned Codex off.')).toBeVisible();
    expect(pop.queryByRole('textbox', { name: 'Search models' })).toBeNull();
    expect(pop.queryByRole('listbox', { name: 'Model' })).toBeNull();
    expect(pop.queryByRole('group', { name: 'Reasoning' })).toBeNull();
    // Looking at the tab changes nothing.
    expect(await chip(MODEL)).toHaveTextContent('Opus 5.5');
  });

  it('sends the model picked, and sets the agent only with a model', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, MODEL, MODEL);
    // Switching the tab alone changes nothing.
    await user.click(pop.getByRole('tab', { name: 'Codex' }));
    expect(pop.getByRole('option', { name: /GPT-6\.1-Sol/ })).toBeVisible();
    expect(pop.queryByRole('option', { name: /Opus 5\.5/ })).toBeNull();
    expect(await chip(MODEL)).toHaveTextContent('Opus 5.5');
    await user.click(pop.getByRole('option', { name: /GPT-6-Astra/ }));
    expect(await chip(MODEL)).toHaveTextContent('GPT-6-Astra');
    const body = await sendMessage(user);
    expect(body).toMatchObject({ agent: 'codex', model: 'gpt-6-astra' });
  });

  it('sends a model of the default agent without an agent', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, MODEL, MODEL);
    await user.click(pop.getByRole('option', { name: /Sonnet 5\.5/ }));
    const body = await sendMessage(user);
    expect(body).toMatchObject({ model: 'claude-sonnet-5-5' });
    expect(body).not.toHaveProperty('agent');
  });

  it('searches the models of the tab', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, MODEL, MODEL);
    await user.type(pop.getByRole('textbox', { name: 'Search models' }), 'sonnet');
    expect(pop.getAllByRole('option').map((o) => o.textContent)).toEqual(['Sonnet 5.5']);
    await user.clear(pop.getByRole('textbox', { name: 'Search models' }));
    await user.click(pop.getByRole('tab', { name: 'Codex' }));
    await user.type(pop.getByRole('textbox', { name: 'Search models' }), '5.6');
    expect(pop.getAllByRole('option').map((o) => o.textContent)).toEqual([
      'GPT-5.6-Sol',
      'GPT-5.6-Terra',
      'GPT-5.6-Luna',
    ]);
    await user.clear(pop.getByRole('textbox', { name: 'Search models' }));
    await user.type(pop.getByRole('textbox', { name: 'Search models' }), 'zzz');
    expect(pop.getByText('No model matches')).toBeVisible();
  });

  it("offers only the model's own efforts, and fast mode only on a fast model", async () => {
    const user = userEvent.setup();
    await open('/threads');
    let pop = await openChip(user, MODEL, MODEL);
    // Opus 5.5 has fast mode; Claude Code names no default effort, so none is pressed.
    expect(pop.getByRole('switch', { name: 'Fast mode' })).toBeVisible();
    const efforts = () =>
      within(pop.getByRole('group', { name: 'Reasoning' }))
        .getAllByRole('button')
        .map((b) => `${b.textContent}${b.getAttribute('aria-pressed') === 'true' ? '*' : ''}`);
    expect(efforts()).toEqual(['Low', 'Medium', 'High', 'Extra high', 'Max']);
    await user.click(pop.getByRole('option', { name: /Fable 5\.1/ }));
    pop = await openChip(user, MODEL, MODEL);
    expect(pop.queryByRole('switch', { name: 'Fast mode' })).toBeNull();
    // GPT-5.5 stops at Extra high; Codex names its default effort.
    await user.click(pop.getByRole('tab', { name: 'Codex' }));
    await user.click(pop.getByRole('option', { name: /GPT-5\.5/ }));
    expect(await chip(MODEL)).toHaveTextContent('GPT-5.5Medium');
    pop = await openChip(user, MODEL, MODEL);
    expect(efforts()).toEqual(['Low', 'Medium*', 'High', 'Extra high']);
    expect(pop.queryByRole('switch', { name: 'Fast mode' })).toBeNull();
  });

  it('follows a Codex default: shown, and labelled Default on its tab', async () => {
    const setting = mockState.system.settings.find((s) => s.key === 'threads.default_agent');
    if (setting) setting.effective = 'codex';
    const user = userEvent.setup();
    await open('/threads');
    expect(await chip(MODEL)).toHaveTextContent('GPT-6.1-SolLow');
    const pop = await openChip(user, MODEL, MODEL);
    const codex = pop.getByRole('tab', { name: 'Codex' });
    expect(codex).toHaveAttribute('aria-selected', 'true');
    expect(codex).toHaveTextContent('Default');
  });
});

describe('who can use each agent (OS5b-1)', () => {
  it("the owner's case: only Codex connected makes Codex the default, Claude Code says why", async () => {
    seedMockOnlyCodex();
    const user = userEvent.setup();
    await open('/threads');
    expect(await chip(MODEL)).toHaveTextContent('GPT-6.1-Sol');
    const pop = await openChip(user, MODEL, MODEL);
    const tabs = pop.getAllByRole('tab');
    expect(tabs.map((t) => t.getAttribute('aria-label'))).toEqual([
      'Codex',
      'Claude Code',
      'OpenCode',
    ]);
    expect(tabs[0]).toHaveAttribute('aria-selected', 'true');
    expect(tabs[0]).toHaveTextContent('Default');
    for (const tab of tabs) expect(tab).toBeEnabled();
    expect(pop.getAllByRole('option')).toHaveLength(8);
    await user.click(pop.getByRole('tab', { name: 'Claude Code' }));
    expect(pop.getByText('Could not load models for Claude Code.')).toBeVisible();
    expect(pop.getByRole('link', { name: 'Not connected' })).toHaveAttribute(
      'href',
      '/admin/threads.pool',
    );
    expect(pop.getByText('Connect a Claude account in AI accounts.')).toBeVisible();
    await user.click(pop.getByRole('tab', { name: 'OpenCode' }));
    expect(pop.getByText('Could not load models for OpenCode.')).toBeVisible();
    await user.keyboard('{Escape}');
    // Codex is the server's default too, so the body names no agent.
    const body = await sendMessage(user);
    expect(body).not.toHaveProperty('agent');
    expect(posts()).toHaveLength(1);
  });

  it('gives a member the reason as text, never a link to Admin', async () => {
    seedMockOnlyCodex();
    const user = userEvent.setup();
    await open('/threads', { user: 1 });
    const pop = await openChip(user, MODEL, MODEL);
    await user.click(pop.getByRole('tab', { name: 'Claude Code' }));
    expect(pop.getByText('Not connected')).toBeVisible();
    expect(pop.queryByRole('link', { name: 'Not connected' })).toBeNull();
    expect(pop.getByText('Ask an administrator to connect a Claude account.')).toBeVisible();
  });

  it('says Select model, holds Send and says what to do when the agent cannot be used', async () => {
    mockThreads.buckets.clear();
    const user = userEvent.setup();
    await open('/threads');
    const face = await chip(MODEL);
    expect(face).toHaveTextContent(/^Select model$/);
    expect(face.querySelector('[role="img"]')).toBeNull();
    expect(
      (await screen.findByText('Connect a Claude account in AI accounts.')).closest(
        '[role="status"]',
      ),
    ).not.toBeNull();
    await user.type(await composer(), 'Check the links{Enter}');
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled();
    expect(posts()).toHaveLength(0);
  });

  it('marks a sign-in the provider refused', async () => {
    for (const b of mockThreads.buckets.values())
      if (b.provider === 'anthropic') b.status = 'unhealthy';
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, MODEL, MODEL);
    await user.click(pop.getByRole('tab', { name: 'Claude Code' }));
    expect(pop.getByRole('link', { name: 'Sign-in expired' })).toBeVisible();
  });

  it('disables an OpenCode model whose vendor has no key, with the reason', async () => {
    // The fixtures hold an Anthropic API key and no OpenAI one.
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, MODEL, MODEL);
    await user.click(pop.getByRole('tab', { name: 'OpenCode' }));
    const gpt = pop.getByRole('option', { name: /GPT-6\.1 Sol/ });
    expect(gpt).toBeDisabled();
    expect(gpt).toHaveTextContent('No OpenAI API key is connected.');
    expect(gpt).toHaveTextContent('OpenAI');
    const opus = pop.getByRole('option', { name: /Claude Opus 5\.5/ });
    expect(opus).toBeEnabled();
    expect(opus).toHaveTextContent('Anthropic');
  });

  it('applies CLI not found and the host listing only on Worktree', async () => {
    addLocal();
    mockThreads.hostCatalog.claude = 'missing';
    mockThreads.hostCatalog.codex = {
      default_model: 'gpt-6.2-sol',
      model_options: [
        {
          id: 'gpt-6.2-sol',
          label: 'GPT-6.2-Sol',
          efforts: ['low', 'medium', 'high'],
          default_effort: 'medium',
          fast: false,
          plan_mode: false,
          context_window: null,
        },
      ],
    };
    const user = userEvent.setup();
    await open('/threads');
    // On the remote default runner, Claude Code runs in the thread image: nothing applies.
    expect(await chip(MODEL)).toHaveTextContent('Opus 5.5');
    let pop = await openChip(user, MODEL, MODEL);
    expect(pop.getAllByRole('option').length).toBe(4);
    await user.keyboard('{Escape}');
    const machine = await openChip(user, MACHINE, MACHINE);
    await user.click(machine.getByRole('button', { name: /Worktree/ }));
    await user.keyboard('{Escape}');
    // On this computer Claude Code's CLI is missing: the default moves to Codex and its host list.
    expect(await chip(MODEL)).toHaveTextContent('GPT-6.2-SolMedium');
    pop = await openChip(user, MODEL, MODEL);
    expect(pop.getByRole('tab', { name: 'Codex' })).toHaveTextContent('Default');
    expect(pop.getAllByRole('option').map((o) => o.textContent)).toEqual(['GPT-6.2-SolDefault']);
    await user.click(pop.getByRole('tab', { name: 'Claude Code' }));
    expect(pop.getByText('Could not load models for Claude Code.')).toBeVisible();
    expect(pop.getByRole('link', { name: 'CLI not found' })).toHaveAttribute(
      'href',
      '/admin/threads.runners',
    );
    await user.keyboard('{Escape}');
    const body = await sendMessage(user);
    expect(body).toMatchObject({ agent: 'codex', runner: 'managed-local' });
    expect(body).not.toHaveProperty('model');
  });

  it('keeps Claude Code on a remote runner when only this computer lacks its CLI', async () => {
    addLocal();
    mockThreads.hostCatalog.claude = 'missing';
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, MODEL, MODEL);
    expect(pop.getByRole('tab', { name: 'Claude Code' })).toHaveTextContent('Default');
    expect(pop.queryByText('Could not load models for Claude Code.')).toBeNull();
    await user.keyboard('{Escape}');
    const body = await sendMessage(user);
    expect(body).not.toHaveProperty('agent');
  });
});

describe('the permission chip', () => {
  it('lists the modes, marks the default and sends the mode picked', async () => {
    const user = userEvent.setup();
    await open('/threads');
    expect(await chip(PERMISSION)).toHaveTextContent('Full access');
    const pop = await openChip(user, PERMISSION, PERMISSION);
    expect(pop.getByRole('button', { name: /Full access/ })).toHaveTextContent('Default');
    expect(
      pop.getByText(
        'Effects outside the machine are always checked: review policies and protected branches.',
      ),
    ).toBeVisible();
    await user.click(pop.getByRole('button', { name: /Ask first/ }));
    expect(await chip(PERMISSION)).toHaveTextContent('Ask first');
    const body = await sendMessage(user);
    expect(body).toMatchObject({ autonomy: 'ask' });
  });

  it('disables a mode the agent lacks, naming the agents that have it', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const model = await openChip(user, MODEL, MODEL);
    await user.click(model.getByRole('tab', { name: 'Codex' }));
    await user.click(model.getByRole('option', { name: /GPT-6\.1-Sol/ }));
    const pop = await openChip(user, PERMISSION, PERMISSION);
    for (const mode of [/Approve for me/, /Ask first/]) {
      const row = pop.getByRole('button', { name: mode });
      expect(row).toBeDisabled();
      expect(row).toHaveTextContent('· Claude Code only');
    }
  });
});

describe('the project chip', () => {
  it('shows the project by name with the repos it checks out and their base branches', async () => {
    const user = userEvent.setup();
    await open('/threads');
    expect(await chip(PROJECT)).toHaveTextContent('Default');
    const pop = await openChip(user, PROJECT, 'Project');
    expect(pop.getByText('Repos it will check out (1)')).toBeVisible();
    expect(pop.getByText('acme-app')).toBeVisible();
    expect(pop.getByText('main')).toBeVisible();
    // Projects are off: one project, nothing to switch to.
    expect(pop.queryByText('Picking another project switches the app to it.')).toBeNull();
  });

  it('says so when the project binds no repos', async () => {
    mockThreads.projects.forEach((p) => {
      p.repos = [];
    });
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, PROJECT, 'Project');
    expect(pop.getByText('Repos it will check out (0)')).toBeVisible();
    expect(pop.getByText('No repos. The agent still has the project’s context.')).toBeVisible();
  });

  it('lists the person’s projects with a check on the current one, and switches the app', async () => {
    initProjects({
      ...mockBootstrap,
      isolation: true,
      projects: [
        { id: 'p-default', slug: 'default', name: 'Default', role: 'member', modules: [] },
        { id: 'p-halcyon', slug: 'halcyon', name: 'Website', role: 'member', modules: [] },
      ],
    });
    const user = userEvent.setup();
    const { router } = await open('/default/threads');
    const pop = await openChip(user, PROJECT, 'Project');
    expect(pop.getByRole('button', { name: 'Default' })).toHaveAttribute('aria-current', 'true');
    expect(pop.getByText('Picking another project switches the app to it.')).toBeVisible();
    await user.click(pop.getByRole('button', { name: 'Website' }));
    await waitFor(() => {
      expect(router.history.location.pathname).toBe('/halcyon/threads');
    });
  });
});

describe('the machine chip (OV4e runner choice)', () => {
  it('shows the preselected runner and its size', async () => {
    await open('/threads');
    const trigger = await chip(MACHINE);
    expect(trigger).toHaveTextContent('lab-docker');
    expect(trigger).toHaveTextContent('4 vCPU');
  });

  it('preselects the default of the project when it has one', async () => {
    asProject('halcyon', 'Website');
    await open('/threads');
    expect(await chip(MACHINE)).toHaveTextContent('k8s-prod');
  });

  it('lists the remote runners with their state, and a draining one cannot be chosen', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, MACHINE, MACHINE);
    expect(pop.getByText('Remote machine')).toBeVisible();
    const names = ['lab-docker', 'k8s-prod', 'mac-mini', 'build-box', 'spare-vm', 'edge-arm'];
    for (const name of names)
      expect(pop.getByRole('button', { name: new RegExp(name) })).toBeVisible();
    const lab = pop.getByRole('button', { name: /lab-docker/ });
    expect(lab).toHaveAttribute('aria-pressed', 'true');
    expect(within(lab).getByText('Default')).toBeVisible();
    expect(within(lab).getByText('Online')).toBeVisible();
    expect(within(lab).getByText('1/4')).toBeVisible();
    expect(pop.getByRole('button', { name: /mac-mini/ })).toHaveTextContent('Full');
    expect(pop.getByRole('button', { name: /build-box/ })).toHaveTextContent('Offline');
    expect(pop.getByRole('button', { name: /spare-vm/ })).toHaveTextContent('Never connected');
    const draining = pop.getByRole('button', { name: /edge-arm/ });
    expect(draining).toHaveTextContent('Draining');
    expect(draining).toBeDisabled();
  });

  it('says the thread will wait for a full, offline or never connected runner', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, MACHINE, MACHINE);
    expect(pop.queryByText(/the thread will start when/)).toBeNull();
    for (const [name, sentence] of [
      ['mac-mini', 'mac-mini is full (2/2); the thread will start when a slot frees.'],
      [
        'build-box',
        `build-box is offline (last seen ${clockTime(RUNNER_LAST_SEEN)}); the thread will start when it reconnects.`,
      ],
      ['spare-vm', 'spare-vm has not connected yet; the thread will start when it connects.'],
    ] as const) {
      await user.click(pop.getByRole('button', { name: new RegExp(name) }));
      expect(await pop.findByText(sentence)).toBeVisible();
    }
    await user.click(pop.getByRole('button', { name: /lab-docker/ }));
    await waitFor(() => {
      expect(pop.queryByText(/the thread will start when/)).toBeNull();
    });
  });

  it('sends no runner while the default is chosen, and the runner when the person changed it', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, MACHINE, MACHINE);
    await user.click(pop.getByRole('button', { name: /k8s-prod/ }));
    expect(await chip(MACHINE)).toHaveTextContent('k8s-prod');
    await user.click(pop.getByRole('button', { name: /lab-docker/ }));
    await user.keyboard('{Escape}');
    const body = await sendMessage(user);
    expect(body).not.toHaveProperty('runner');
  });

  it('sends the runner the person picked', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, MACHINE, MACHINE);
    await user.click(pop.getByRole('button', { name: /k8s-prod/ }));
    await user.keyboard('{Escape}');
    const body = await sendMessage(user);
    expect(body).toMatchObject({ runner: 'k8s-prod' });
    expect(mockThreads.writes).toHaveLength(1);
  });

  it.each([
    ['draining', true, 'edge-arm is draining; pick a runner.'],
    ['disabled', true, 'edge-arm is turned off; pick a runner.'],
    ['retired', true, 'edge-arm was unpaired; pick a runner.'],
    ['online', false, 'You may not use edge-arm; pick a runner.'],
  ] as const)(
    'asks for a runner when the default cannot be used: %s',
    async (state, allowed, sentence) => {
      mockThreads.runnerChoice.instanceDefault = { name: 'edge-arm', state, allowed };
      const user = userEvent.setup();
      await open('/threads');
      const trigger = await chip(MACHINE);
      expect(trigger).toHaveTextContent('Pick a runner');
      const pop = await openChip(user, MACHINE, MACHINE);
      expect(pop.getByRole('alert')).toHaveTextContent(sentence);
    },
  );

  it('sends the runner picked when the default could not be used', async () => {
    mockThreads.runnerChoice.instanceDefault = {
      name: 'edge-arm',
      state: 'draining',
      allowed: true,
    };
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, MACHINE, MACHINE);
    await user.click(pop.getByRole('button', { name: /lab-docker/ }));
    await user.keyboard('{Escape}');
    const body = await sendMessage(user);
    expect(body).toMatchObject({ runner: 'lab-docker' });
  });

  // Mockup `ntSend`: "Pick a runner first" opens the machine popover; the old dialog's test.
  it('asks for a runner when none is chosen, and sends nothing', async () => {
    mockThreads.runnerChoice.instanceDefault = {
      name: 'edge-arm',
      state: 'draining',
      allowed: true,
    };
    const user = userEvent.setup();
    await open('/threads');
    expect(await chip(MACHINE)).toHaveTextContent('Pick a runner');
    await user.type(await composer(), 'Check the links{Enter}');
    expect(await screen.findByRole('dialog', { name: MACHINE })).toBeVisible();
    const ask = await screen.findByText('Pick a runner.');
    expect(ask).toHaveAttribute('role', 'alert');
    expect(ask.closest('div')).toContainElement(await chip(MACHINE));
    expect(posts()).toHaveLength(0);
    await user.keyboard('{Escape}');
    await user.click(screen.getByRole('button', { name: 'Send' }));
    expect(await screen.findByRole('dialog', { name: MACHINE })).toBeVisible();
    expect(posts()).toHaveLength(0);
    // Picking one clears the line, and the send goes out.
    await user.click(
      within(await screen.findByRole('dialog', { name: MACHINE })).getByRole('button', {
        name: /lab-docker/,
      }),
    );
    expect(screen.queryByText('Pick a runner.')).toBeNull();
    await user.keyboard('{Escape}');
    await user.click(screen.getByRole('button', { name: 'Send' }));
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toMatchObject({ message: 'Check the links', runner: 'lab-docker' });
  });

  it('shows no runner to pick when the server lists none and has no default', async () => {
    mockThreads.runnerChoice.runners = [];
    mockThreads.runnerChoice.instanceDefault = null;
    const user = userEvent.setup();
    await open('/threads');
    expect(await chip(MACHINE)).not.toHaveTextContent('Pick a runner');
    const pop = await openChip(user, MACHINE, MACHINE);
    expect(pop.queryByText('Remote machine')).toBeNull();
    await user.keyboard('{Escape}');
    const body = await sendMessage(user);
    expect(body).not.toHaveProperty('runner');
  });

  it('sends the size, the image channel and the hours to keep awake', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, MACHINE, MACHINE);
    const sizes = within(pop.getByRole('group', { name: 'Size' }));
    expect(sizes.getByRole('button', { name: /4 vCPU/ })).toHaveAttribute('aria-pressed', 'true');
    expect(sizes.getByRole('button', { name: /4 vCPU/ })).toHaveTextContent('Default');
    await user.click(sizes.getByRole('button', { name: /8 vCPU/ }));
    expect(await chip(MACHINE)).toHaveTextContent('8 vCPU');
    const channels = within(pop.getByRole('group', { name: 'Image channel' }));
    expect(channels.getByRole('button', { name: /Stable/ })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    // Mockup `machinePop`: the default channel is marked.
    expect(channels.getByRole('button', { name: /Stable/ })).toHaveTextContent('Default');
    expect(channels.getByRole('button', { name: /Canary/ })).not.toHaveTextContent('Default');
    await user.click(channels.getByRole('button', { name: 'Canary' }));
    const hours = pop.getByRole('spinbutton', { name: 'Keep awake' });
    expect(hours).toHaveAttribute('placeholder', 'Off');
    expect(pop.getByText('hours')).toBeVisible();
    await user.type(hours, '3');
    await user.keyboard('{Escape}');
    const body = await sendMessage(user);
    expect(body).toMatchObject({ size: '8x32', image_channel: 'canary', keep_awake_hours: 3 });
  });

  it('sends nothing for the size, channel and keep awake while they are untouched', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const body = await sendMessage(user);
    for (const absent of ['size', 'image_channel', 'keep_awake_hours', 'runner', 'base_branch'])
      expect(body).not.toHaveProperty(absent);
  });

  it('shows Worktree when a local runner is listed, and sends it', async () => {
    addLocal();
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, MACHINE, MACHINE);
    expect(pop.getByText('This computer')).toBeVisible();
    // The local runner is not a remote machine.
    expect(pop.queryByRole('button', { name: /managed-local/ })).toBeNull();
    const worktree = pop.getByRole('button', { name: /Worktree/ });
    expect(worktree).toHaveTextContent('A new git worktree for this thread');
    await user.click(worktree);
    expect(await chip(MACHINE)).toHaveTextContent('Worktree');
    // A local runner has a fixed size.
    for (const button of within(pop.getByRole('group', { name: 'Size' })).getAllByRole('button'))
      expect(button).toBeDisabled();
    await user.keyboard('{Escape}');
    const body = await sendMessage(user);
    expect(body).toMatchObject({ runner: 'managed-local' });
  });

  // Mockup `machinePop`: a worktree has no image channel and is not kept awake.
  it('disables the image channel and keep awake for Worktree, and sends neither', async () => {
    addLocal();
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, MACHINE, MACHINE);
    const channels = within(pop.getByRole('group', { name: 'Image channel' }));
    await user.click(channels.getByRole('button', { name: /Canary/ }));
    const hours = pop.getByRole('spinbutton', { name: 'Keep awake' });
    await user.type(hours, '3');
    expect(channels.getByRole('button', { name: /Canary/ })).toBeEnabled();
    expect(hours).toBeEnabled();
    await user.click(pop.getByRole('button', { name: /Worktree/ }));
    for (const button of channels.getAllByRole('button')) {
      expect(button).toBeDisabled();
      expect(button).toHaveAttribute('aria-pressed', 'false');
    }
    expect(hours).toBeDisabled();
    await user.keyboard('{Escape}');
    const body = await sendMessage(user);
    expect(body).toMatchObject({ runner: 'managed-local' });
    expect(body).not.toHaveProperty('image_channel');
    expect(body).not.toHaveProperty('keep_awake_hours');
  });

  it('says why This computer is unavailable, in plain words, to an administrator', async () => {
    server.use(
      http.get('/api/v1/admin/local-runner', () =>
        HttpResponse.json({
          available: false,
          enabled: false,
          state: 'off',
          profile: 'managed-local',
          last_error: null,
          reasons: [
            { code: 'tools_missing', message: 'Missing tools: wrapt-threadd.' },
            { code: 'toolchain_missing', message: 'No verified toolchain bundle: none.' },
          ],
        }),
      ),
    );
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, MACHINE, MACHINE);
    expect(
      await pop.findByText('The tools threads need on this computer are not installed yet.'),
    ).toBeVisible();
    expect(
      pop.getByText('Some programs threads need are not installed on this computer.'),
    ).toBeVisible();
    expect(pop.queryByText(/wrapt-threadd/)).toBeNull();
  });

  it('explains Worktree when no local runner is listed', async () => {
    server.use(
      http.get('/api/v1/admin/local-runner', () => new HttpResponse(null, { status: 404 })),
    );
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, MACHINE, MACHINE);
    expect(
      pop.getByText('On a local instance, threads can also run in a worktree on this computer.'),
    ).toBeVisible();
    expect(pop.queryByRole('button', { name: /Worktree/ })).toBeNull();
  });
});

describe('the branch chip', () => {
  it('shows each repo’s base branch by default', async () => {
    await open('/threads');
    const trigger = await chip(BRANCH);
    expect(trigger).toHaveTextContent('Branch from:');
    expect(trigger).toHaveTextContent('main');
  });

  it('offers the base branches and the branches of the project’s threads, and sends the pick', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, BRANCH, 'Branch from');
    expect(pop.getByRole('button', { name: /Each repo’s base branch/ })).toBeVisible();
    expect(
      pop.getByText(/The thread works on a new branch made from this one in every repo/),
    ).toBeVisible();
    expect(await pop.findByText('Other branches')).toBeVisible();
    const others = pop
      .getAllByRole('button')
      .filter((b) => b.querySelector('svg') && /^[a-z0-9]+-?[\w/.-]+$/.test(b.textContent));
    expect(others.length).toBeGreaterThan(0);
    const branch = others[0]?.textContent ?? '';
    await user.click(others[0] as HTMLElement);
    expect(await chip(BRANCH)).toHaveTextContent(branch);
    const body = await sendMessage(user);
    expect(body).toMatchObject({ base_branch: branch });
  });

  it('offers a typed name that matches nothing', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, BRANCH, 'Branch from');
    await user.type(pop.getByRole('textbox', { name: 'Search branches' }), 'release/2026-12');
    await user.click(await pop.findByRole('button', { name: 'Use “release/2026-12”' }));
    expect(await chip(BRANCH)).toHaveTextContent('release/2026-12');
    const body = await sendMessage(user);
    expect(body).toMatchObject({ base_branch: 'release/2026-12' });
  });

  it('goes back to each repo’s base branch', async () => {
    const user = userEvent.setup();
    await open('/threads');
    let pop = await openChip(user, BRANCH, 'Branch from');
    await user.type(pop.getByRole('textbox', { name: 'Search branches' }), 'feature/x');
    await user.click(await pop.findByRole('button', { name: 'Use “feature/x”' }));
    pop = await openChip(user, BRANCH, 'Branch from');
    await user.click(pop.getByRole('button', { name: /Each repo’s base branch/ }));
    expect(await chip(BRANCH)).toHaveTextContent('main');
    const body = await sendMessage(user);
    expect(body).not.toHaveProperty('base_branch');
  });

  it('is disabled, with the reason, on a runner whose machines cannot start from a branch', async () => {
    const user = userEvent.setup();
    await open('/threads');
    expect(await chip(BRANCH)).toBeEnabled();
    const pop = await openChip(user, MACHINE, MACHINE);
    await user.click(pop.getByRole('button', { name: /spare-vm/ }));
    await user.keyboard('{Escape}');
    const branch = await chip(
      "This runner's machine image cannot start from a branch; rebuild the thread image.",
    );
    expect(branch).toBeDisabled();
    expect(branch).toHaveAccessibleDescription(
      "This runner's machine image cannot start from a branch; rebuild the thread image.",
    );
  });

  it('forgets a branch picked before the runner was changed to one that cannot start from it', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const branches = await openChip(user, BRANCH, 'Branch from');
    await user.type(branches.getByRole('textbox', { name: 'Search branches' }), 'feature/x');
    await user.click(await branches.findByRole('button', { name: 'Use “feature/x”' }));
    const pop = await openChip(user, MACHINE, MACHINE);
    await user.click(pop.getByRole('button', { name: /spare-vm/ }));
    await user.keyboard('{Escape}');
    const body = await sendMessage(user);
    expect(body).toMatchObject({ runner: 'spare-vm' });
    expect(body).not.toHaveProperty('base_branch');
  });

  it('shows a 422 at /base_branch under the branch chip', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const pop = await openChip(user, BRANCH, 'Branch from');
    await user.type(pop.getByRole('textbox', { name: 'Search branches' }), 'feature/x');
    await user.click(await pop.findByRole('button', { name: 'Use “feature/x”' }));
    // The runner's machine image went stale after the options were read: the server refuses.
    for (const r of mockThreads.runnerChoice.runners) r.guest_capabilities = [];
    await user.type(await composer(), 'Check the links{Enter}');
    const alert = await screen.findByText(
      "This runner's machine image cannot start from a branch; rebuild the thread image.",
    );
    expect(alert).toHaveAttribute('role', 'alert');
    expect(alert.closest('div')).toContainElement(await chip(BRANCH));
  });
});

// Mockup `ntSend`: the next draft starts with the agent, model, permission, runner, size, channel
// and keep-awake just used; the text, the task, the start branch and the skills go.
describe('the next draft', () => {
  it('keeps the choices just used and drops the text, the task and the start branch', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads?task=T-1');
    expect(await screen.findByText('Prepare the product demo')).toBeVisible();
    const model = await openChip(user, MODEL, MODEL);
    await user.click(model.getByRole('option', { name: /Sonnet 5\.5/ }));
    const permission = await openChip(user, PERMISSION, PERMISSION);
    await user.click(permission.getByRole('button', { name: /Ask first/ }));
    const machine = await openChip(user, MACHINE, MACHINE);
    await user.click(machine.getByRole('button', { name: /k8s-prod/ }));
    await user.click(
      within(machine.getByRole('group', { name: 'Size' })).getByRole('button', { name: /8 vCPU/ }),
    );
    await user.click(
      within(machine.getByRole('group', { name: 'Image channel' })).getByRole('button', {
        name: /Canary/,
      }),
    );
    await user.type(machine.getByRole('spinbutton', { name: 'Keep awake' }), '3');
    await user.keyboard('{Escape}');
    const branches = await openChip(user, BRANCH, 'Branch from');
    await user.type(branches.getByRole('textbox', { name: 'Search branches' }), 'feature/x');
    await user.click(await branches.findByRole('button', { name: 'Use “feature/x”' }));
    const first = await sendMessage(user, 'First thread');
    expect(first).toMatchObject({ task: 'T-1', base_branch: 'feature/x', runner: 'k8s-prod' });
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/threads\/TH-\d+$/);
    });

    await act(async () => {
      await router.navigate({ to: '/threads' });
    });
    expect(await composer()).toHaveValue('');
    expect(screen.queryByRole('button', { name: 'Remove task' })).toBeNull();
    expect(await chip(BRANCH)).toHaveTextContent('main');
    expect(await chip(MODEL)).toHaveTextContent('Sonnet 5.5');
    expect(await chip(PERMISSION)).toHaveTextContent('Ask first');
    expect(await chip(MACHINE)).toHaveTextContent('k8s-prod');
    await user.type(await composer(), 'Second thread{Enter}');
    await waitFor(() => {
      expect(posts()).toHaveLength(2);
    });
    expect(posts()[1]?.body).toEqual({
      message: 'Second thread',
      project: 'default',
      model: 'claude-sonnet-5-5',
      autonomy: 'ask',
      runner: 'k8s-prod',
      size: '8x32',
      image_channel: 'canary',
      keep_awake_hours: 3,
    });
  });
});

// `?from=TH-n` (the recovery link of a missing start branch) replaces the draft: nothing of an
// abandoned draft survives (TC3 review).
describe('?from=', () => {
  it('replaces an abandoned draft with the thread’s own: no task, base branches, its channel', async () => {
    const source = mockThreads.threads.get('TH-7')?.thread;
    if (!source || source.task) throw new Error('fixture TH-7: a thread with no task');
    const user = userEvent.setup();
    const { router } = await open('/threads?task=T-1');
    expect(await screen.findByText('Prepare the product demo')).toBeVisible();
    await user.type(await composer(), 'Abandoned words');
    const branches = await openChip(user, BRANCH, 'Branch from');
    await user.type(branches.getByRole('textbox', { name: 'Search branches' }), 'feature/x');
    await user.click(await branches.findByRole('button', { name: 'Use “feature/x”' }));
    const machine = await openChip(user, MACHINE, MACHINE);
    await user.click(machine.getByRole('button', { name: /k8s-prod/ }));
    await user.click(
      within(machine.getByRole('group', { name: 'Image channel' })).getByRole('button', {
        name: /Canary/,
      }),
    );
    await user.type(machine.getByRole('spinbutton', { name: 'Keep awake' }), '3');
    await user.keyboard('{Escape}');

    await act(async () => {
      await router.navigate({ to: '/threads', search: { from: 'TH-7' } });
    });
    await waitFor(async () => {
      expect(await composer()).toHaveValue(source.goal);
    });
    await waitFor(() => {
      expect(router.state.location.search).toEqual({});
    });
    expect(screen.queryByRole('button', { name: 'Remove task' })).toBeNull();
    expect(await chip(BRANCH)).toHaveTextContent('main');
    expect(await chip(MACHINE)).toHaveTextContent('lab-docker');
    await user.click(screen.getByRole('button', { name: 'Send' }));
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    const body = posts()[0]?.body as Record<string, unknown>;
    expect(body).toMatchObject({
      message: source.goal,
      model: source.model,
      autonomy: source.autonomy,
      size: source.size,
      image_channel: source.image_channel,
    });
    for (const absent of ['task', 'title', 'base_branch', 'runner', 'keep_awake_hours'])
      expect(body).not.toHaveProperty(absent);
  });
});

describe('the + menu', () => {
  const plus = async () => {
    await composer();
    return screen.findByRole('button', { name: 'Add' });
  };
  const openMenu = async (user: ReturnType<typeof userEvent.setup>) => {
    await user.click(await plus());
    return within(await screen.findByRole('dialog', { name: 'Add' }));
  };

  it('lists Attach files, a separator, Link a task, Skills, Plan first, Make it a loop… and Plugins', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const menu = await openMenu(user);
    expect(menu.getAllByRole('menuitem').map((i) => i.textContent.replace(/[\d]+$/, ''))).toEqual([
      'Attach files',
      'Link a task',
      'Skills',
      'Plan first',
      'Make it a loop…',
      'Plugins',
    ]);
    expect(menu.getByRole('separator')).toBeInTheDocument();
  });

  it('links a task found by search, and the thread starts from it', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const menu = await openMenu(user);
    await user.click(menu.getByRole('menuitem', { name: 'Link a task' }));
    expect(
      screen.getByText(
        'The agent reads the task and what it links to: the call, notes, company and test.',
      ),
    ).toBeVisible();
    await user.type(await screen.findByRole('combobox', { name: 'Task' }), 'quality');
    await user.click(await screen.findByRole('option', { name: /T-205/ }, { timeout: 3000 }));
    expect(await screen.findByText('T-205')).toBeVisible();
    await user.type(await composer(), '{Enter}');
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toMatchObject({
      task: 'T-205',
      message: 'Work on [[T-205]].',
    });
  });

  it('has no Link a task or Make it a loop… while Tasks and Loops are off, and no plugin that is off', async () => {
    server.use(
      http.get('/api/v1/plugins/availability', () =>
        HttpResponse.json({
          items: [
            { id: 'tasks', state: 'disabled' },
            { id: 'loops', state: 'disabled' },
            { id: 'threads', state: 'enabled' },
          ],
        }),
      ),
    );
    const user = userEvent.setup();
    await open('/threads');
    await composer();
    await waitFor(async () => {
      await user.click(await plus());
      const menu = within(await screen.findByRole('dialog', { name: 'Add' }));
      expect(menu.queryByRole('menuitem', { name: 'Link a task' })).toBeNull();
      expect(menu.queryByRole('menuitem', { name: 'Make it a loop…' })).toBeNull();
    });
    const menu = within(screen.getByRole('dialog', { name: 'Add' }));
    await user.click(menu.getByRole('menuitem', { name: 'Plugins' }));
    const group = within(await screen.findByRole('group', { name: 'Plugins' }));
    await waitFor(() => {
      expect(group.getByText('Threads')).toBeVisible();
    });
    expect(group.queryByText('Tasks')).toBeNull();
  });

  it('goes back from a panel with its back header', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const menu = await openMenu(user);
    await user.click(menu.getByRole('menuitem', { name: /^Skills/ }));
    await user.click(await screen.findByRole('button', { name: /^Skills/ }));
    expect(await screen.findByRole('menu', { name: 'Add' })).toBeVisible();
  });

  describe('Skills', () => {
    const box = (name: string) => screen.findByRole('checkbox', { name });
    const openSkills = async (user: ReturnType<typeof userEvent.setup>) => {
      const menu = await openMenu(user);
      await user.click(menu.getByRole('menuitem', { name: /^Skills/ }));
    };

    it('checks the project’s library skills, and lists the built-ins as always on', async () => {
      const user = userEvent.setup();
      await open('/threads');
      await openSkills(user);
      expect(await screen.findByText('From Default; for this thread only')).toBeVisible();
      expect(await box('release-notes')).toBeChecked();
      expect(await box('pr-checklist')).toBeChecked();
      expect(await box('incident-summary')).not.toBeChecked();
      expect(screen.getByText('v3')).toBeVisible();
      expect(screen.getByText('Built-in, always on')).toBeVisible();
      expect(await screen.findByText('wrapt-context')).toBeVisible();
    });

    it('sends no skills while the set is the project’s', async () => {
      const user = userEvent.setup();
      await open('/threads');
      await openSkills(user);
      // Unticking and ticking again lands on the project's set: nothing to send.
      await user.click(await box('pr-checklist'));
      await user.click(await box('pr-checklist'));
      await user.keyboard('{Escape}');
      const body = await sendMessage(user);
      expect(body).not.toHaveProperty('skills');
    });

    it('sends the skills when the person changed them, and the thread keeps them', async () => {
      const user = userEvent.setup();
      const { router } = await open('/threads');
      await openSkills(user);
      await user.click(await box('pr-checklist'));
      await user.click(await box('incident-summary'));
      await user.keyboard('{Escape}');
      const body = await sendMessage(user);
      expect(body).toMatchObject({
        project: 'default',
        skills: ['release-notes', 'incident-summary'],
      });
      await waitFor(() => {
        expect(router.state.location.pathname).toMatch(/^\/threads\/TH-\d+$/);
      });
      const created = [...mockThreads.threads.values()].at(-1);
      expect(created?.thread.skills?.filter((s) => !s.builtin)).toEqual([
        { name: 'release-notes', version: 3, builtin: false },
        { name: 'incident-summary', version: 1, builtin: false },
      ]);
    });

    it('follows the skills of the current project', async () => {
      asProject('halcyon', 'Halcyon');
      const user = userEvent.setup();
      await open('/threads');
      await openSkills(user);
      expect(await box('release-notes')).toBeChecked();
      expect(await box('pr-checklist')).not.toBeChecked();
      expect(await box('incident-summary')).not.toBeChecked();
    });
  });

  it('makes a loop from the text of the box', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads');
    await user.type(await composer(), 'Post the weekly digest');
    const menu = await openMenu(user);
    await user.click(menu.getByRole('menuitem', { name: 'Make it a loop…' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/loops');
    });
    // The loop dialog takes the text; the prompt then leaves the URL (Loops' own tests).
    const dialog = within(await screen.findByRole('dialog', { name: /loop$/ }));
    expect(await dialog.findByRole('textbox', { name: /instructions/i })).toHaveValue(
      'Post the weekly digest',
    );
    await waitFor(() => {
      expect(router.state.location.search).toEqual({ new: 1 });
    });
  });

  it('lists the enabled plugins by name, nine and then "+N more", and their footer', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const menu = await openMenu(user);
    await user.click(menu.getByRole('menuitem', { name: 'Plugins' }));
    expect(await screen.findByText('Tools in every thread')).toBeVisible();
    expect(
      screen.getByText(
        'The agent has the tools of every enabled plugin, within your own access. Admins manage plugins in Admin → Plugins.',
      ),
    ).toBeVisible();
    // Names come from the module manifests, else from the id (Shell, Mail), in name order; the
    // first nine show and "+N more" names the rest in its title (mockup `plusPluginsPop`).
    const group = within(screen.getByRole('group', { name: 'Plugins' }));
    const more = await group.findByText('+6 more');
    expect([...(more.parentElement?.children ?? [])].map((t) => t.textContent)).toEqual([
      'A/B tests',
      'Analytics',
      'Boards',
      'Campaigns',
      'CRM',
      'Loops',
      'Mail',
      'Meetings',
      'Notes',
      '+6 more',
    ]);
    expect(more).toHaveAttribute('title', 'Product, Revenue, Shell, Tasks, Threads, Web');
  });
});

describe('Plan first on the new-thread composer (TC5)', () => {
  it('posts plan_first with the message and is off for the next draft', async () => {
    const user = userEvent.setup();
    await open('/threads');
    await user.click(await screen.findByRole('button', { name: 'Add' }));
    await user.click(
      within(await screen.findByRole('dialog', { name: 'Add' })).getByRole('menuitem', {
        name: /Plan first/,
      }),
    );
    expect(await screen.findByRole('button', { name: 'Turn off plan first' })).toBeVisible();
    const body = await sendMessage(user, 'Plan the pricing page');
    expect(body).toMatchObject({ message: 'Plan the pricing page', plan_first: true });
  });
});

describe('the + menu of a follow-up', () => {
  it('has Attach files, Plan first (disabled for Codex, with the reason) and the Plugins item', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-2');
    await screen.findByLabelText('Message Codex');
    await user.click(await screen.findByRole('button', { name: 'Add' }));
    const menu = within(await screen.findByRole('dialog', { name: 'Add' }));
    expect(menu.getAllByRole('menuitem').map((i) => i.textContent)).toEqual([
      'Attach files',
      'Plan firstNot available for Codex',
      'Plugins',
    ]);
    expect(menu.getByRole('menuitem', { name: /Plan first/ })).toBeDisabled();
    await user.click(menu.getByRole('menuitem', { name: 'Plugins' }));
    expect(await screen.findByText('Tools in every thread')).toBeVisible();
  });
});
