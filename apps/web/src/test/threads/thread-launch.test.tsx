import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http } from 'msw';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { clearClientState } from '@/data/session';
import { problem } from '@/mocks/http';
import { mockThreads, seedMockLocalModels } from '@/mocks/threads';
import { initProjects, resetProjects } from '@/shell/projects/store';
import { mockBootstrap } from '@/shell/mocks/user';
import { open, queryClient, server, setupThreadsWorld } from './harness';

/*
 * Home's *Start a thread* mode (plan E16, HL3; PRD-00 SHL-FR-141): Threads' launch mode over the
 * real route tree and the Threads mock. It sends the message, the first task pill as `task`, the
 * other pills as `context`, and only what Home shows: Model, Machine and Permission. The Threads
 * composer's draft keeps its unsent text and task; only the sticky picks are written back.
 */
setupThreadsWorld();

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
  server.resetHandlers();
  // The Threads draft lives for the session; a sign-out empties it, so each test starts clean.
  await clearClientState();
  resetProjects();
});

const input = () => screen.findByRole('textbox', { name: 'Describe the work' });
const region = () => screen.findByRole('region', { name: 'Start a thread' });
const posts = () =>
  mockThreads.writes.filter((w) => w.method === 'POST' && w.path === '/api/v1/threads');
const MODEL = 'Agent, model and reasoning';
function required<T>(value: T | undefined): T {
  if (value === undefined) throw new Error('Missing fixture');
  return value;
}
const MACHINE = 'Where the thread runs';
const PERMISSION = 'Permission mode';

/** Brings in `ref` with `[[query`; `[[` types one literal `[` in user-event. */
async function pill(user: ReturnType<typeof userEvent.setup>, query: string, ref: string) {
  await user.type(await input(), `[[[[${query}`);
  const list = await screen.findByRole('listbox', { name: 'References' });
  await user.click(await within(list).findByRole('option', { name: new RegExp(ref) }));
  await within(await region()).findByText(ref);
}
const COMPOSER = 'Message for a new thread';
const BRANCH = 'The branch the thread starts from';
type Router = Awaited<ReturnType<typeof open>>['router'];
/** Opens a chip of the screen in view (`within` a region when given); resolves with its popover. */
async function openChip(user: ReturnType<typeof userEvent.setup>, title: string, name = title) {
  await user.click(await screen.findByTitle(title));
  return within(await screen.findByRole('dialog', { name }));
}
/** Goes to `to` in the same app, so the Threads draft (session memory) is the same. */
async function go(router: Router, to: string) {
  await router.navigate({ to } as never);
}

describe('Start a thread on Home', () => {
  it('is the box of Home, with the Model, Machine and Permission chips and no mode switch', async () => {
    await open('/');
    const box = await region();
    expect(await within(box).findByRole('textbox', { name: 'Describe the work' })).toHaveAttribute(
      'placeholder',
      'Describe the work for the agent. Type [[ to bring in a task, deal, note or meeting.',
    );
    expect(await within(box).findByTitle(MODEL)).toHaveTextContent('Opus 5.5');
    expect(within(box).getByTitle(MACHINE)).toHaveTextContent('lab-docker');
    expect(within(box).getByTitle(PERMISSION)).toHaveTextContent('Full access');
    expect(within(box).queryByTitle('Project and the repos it checks out')).toBeNull();
    expect(within(box).queryByTitle('The branch the thread starts from')).toBeNull();
    expect(within(box).queryByRole('button', { name: 'More' })).toBeNull();
    expect(within(box).queryByRole('group', { name: 'Mode' })).toBeNull();
  });

  it("gives the box's menus Home's look and leaves the composer's alone (Home Focus H9)", async () => {
    const user = userEvent.setup();
    const { router } = await open('/');
    const box = await region();
    expect(box.querySelector('.lp-cfg')).not.toBeNull();
    for (const title of [MODEL, MACHINE, PERMISSION]) {
      await user.click(await within(box).findByTitle(title));
      const menu = await screen.findByRole('dialog', { name: title });
      expect(menu).toHaveClass('lp-pop');
      await user.keyboard('{Escape}');
      await waitFor(() => {
        expect(screen.queryByRole('dialog', { name: title })).toBeNull();
      });
    }
    await user.click(within(box).getByRole('button', { name: 'Context' }));
    expect(await screen.findByRole('dialog', { name: 'Add context' })).toHaveClass(
      'lp-pop',
      'lp-ctxp',
    );
    await user.keyboard('{Escape}');
    await go(router, '/threads');
    await user.click(required((await screen.findAllByTitle(MODEL))[0]));
    expect(await screen.findByRole('dialog', { name: MODEL })).not.toHaveClass('lp-pop');
  });

  it('sends the message, the first task pill as task and the other pills as context, then opens the thread', async () => {
    const user = userEvent.setup();
    const { router } = await open('/');
    await user.type(await input(), 'Fix the flaky export ');
    await pill(user, 'quality', 'T-205');
    await pill(user, 'growth', 'M-41');
    await pill(user, 'northwind', 'M-40');
    await user.click(within(await region()).getByRole('button', { name: 'Send' }));
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toEqual({
      message: 'Fix the flaky export',
      task: 'T-205',
      context: ['M-41', 'M-40'],
      project: 'default',
    });
    expect(posts()[0]?.idempotencyKey).toBeTruthy();
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/threads\/TH-\d+$/);
    });
    const key = router.state.location.pathname.split('/').pop() ?? '';
    const created = mockThreads.threads.get(key)?.thread;
    expect(created?.task?.ref).toBe('T-205');
    expect(created?.context.map((c) => c.entity.ref)).toEqual(['T-205', 'M-41', 'M-40']);
  });

  it('starts from a task pill alone with "Work on [[T-n]]."', async () => {
    const user = userEvent.setup();
    await open('/');
    await pill(user, 'quality', 'T-205');
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toMatchObject({ message: 'Work on [[T-205]].', task: 'T-205' });
    expect(posts()[0]?.body).not.toHaveProperty('context');
  });

  it('uses the model and machine picks, and writes them back to the Threads draft', async () => {
    const user = userEvent.setup();
    const { router } = await open('/');
    const box = await region();
    await user.click(await within(box).findByTitle(MODEL));
    const model = within(await screen.findByRole('dialog', { name: MODEL }));
    await user.click(model.getByRole('option', { name: /Sonnet 5\.5/ }));
    await user.click(within(box).getByTitle(MACHINE));
    const machine = within(await screen.findByRole('dialog', { name: MACHINE }));
    await user.click(machine.getByRole('button', { name: /k8s-prod/ }));
    await user.click(
      within(machine.getByRole('group', { name: 'Size' })).getByRole('button', { name: /8 vCPU/ }),
    );
    // Home shows the runner and the size only: no image channel and no keep awake.
    expect(machine.queryByRole('group', { name: 'Image channel' })).toBeNull();
    expect(machine.queryByRole('spinbutton', { name: 'Keep awake' })).toBeNull();
    await user.keyboard('{Escape}');
    await user.type(await input(), 'Check the links{Enter}');
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toEqual({
      message: 'Check the links',
      project: 'default',
      model: 'claude-sonnet-5-5',
      runner: 'k8s-prod',
      size: '8x32',
    });
    // The Threads composer starts from the picks just used.
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/threads\/TH-\d+$/);
    });
    await go(router, '/threads');
    await screen.findByRole('textbox', { name: COMPOSER });
    expect(await screen.findByTitle(MODEL)).toHaveTextContent('Sonnet 5.5');
    expect(screen.getByTitle(MACHINE)).toHaveTextContent('k8s-prod');
    expect(screen.getByTitle(MACHINE)).toHaveTextContent('8 vCPU');
  });

  it('starts from the sticky picks of the Threads draft', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads');
    await screen.findByRole('textbox', { name: COMPOSER });
    const model = await openChip(user, MODEL);
    await user.click(model.getByRole('option', { name: /Sonnet 5\.5/ }));
    const machine = await openChip(user, MACHINE);
    await user.click(machine.getByRole('button', { name: /k8s-prod/ }));
    await user.click(
      within(machine.getByRole('group', { name: 'Size' })).getByRole('button', { name: /8 vCPU/ }),
    );
    await user.keyboard('{Escape}');
    await go(router, '/');
    const box = await region();
    expect(await within(box).findByTitle(MODEL)).toHaveTextContent('Sonnet 5.5');
    expect(within(box).getByTitle(MACHINE)).toHaveTextContent('k8s-prod');
    await user.type(await input(), 'Go{Enter}');
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toMatchObject({
      model: 'claude-sonnet-5-5',
      runner: 'k8s-prod',
      size: '8x32',
    });
  });

  it('never sends what Home does not show, and keeps the composer’s unsent text and task', async () => {
    const user = userEvent.setup();
    // In the Threads composer: a task, unsent text, Approve for me, Plan first, a start branch and
    // hand-picked skills.
    const { router } = await open('/threads?task=T-1');
    const composer = await screen.findByRole('textbox', { name: COMPOSER });
    expect(await screen.findByText('Prepare the product demo')).toBeVisible();
    await user.type(composer, 'Unsent composer text');
    const permission = await openChip(user, PERMISSION);
    await user.click(permission.getByRole('button', { name: /Approve for me/ }));
    await user.click(await screen.findByRole('button', { name: 'Add' }));
    await user.click(
      within(await screen.findByRole('dialog', { name: 'Add' })).getByRole('menuitem', {
        name: /Plan first/,
      }),
    );
    expect(await screen.findByRole('button', { name: 'Turn off plan first' })).toBeVisible();
    await user.click(await screen.findByRole('button', { name: 'Add' }));
    await user.click(
      within(await screen.findByRole('dialog', { name: 'Add' })).getByRole('menuitem', {
        name: /^Skills/,
      }),
    );
    await user.click(await screen.findByRole('checkbox', { name: 'incident-summary' }));
    await user.keyboard('{Escape}');
    const branch = await openChip(user, BRANCH, 'Branch from');
    const others = (await branch.findAllByRole('button')).filter(
      (b) => b.querySelector('svg') && /^[a-z0-9]+-?[\w/.-]+$/.test(b.textContent),
    );
    const picked = others[0]?.textContent ?? '';
    expect(picked).not.toBe('');
    await user.click(others[0] as HTMLElement);
    await user.keyboard('{Escape}');

    // On Home: the permission starts at the server's default, and only the box is sent.
    await go(router, '/');
    const box = await region();
    expect(await within(box).findByTitle(PERMISSION)).toHaveTextContent('Full access');
    await user.type(await input(), 'Start from Home{Enter}');
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toEqual({ message: 'Start from Home', project: 'default' });

    // Back in Threads, the composer still holds its own text, task and choices.
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/threads\/TH-\d+$/);
    });
    await go(router, '/threads');
    expect(await screen.findByRole('textbox', { name: COMPOSER })).toHaveValue(
      'Unsent composer text',
    );
    expect(await screen.findByText('Prepare the product demo')).toBeVisible();
    expect(screen.getByTitle(PERMISSION)).toHaveTextContent('Approve for me');
    expect(screen.getByRole('button', { name: 'Turn off plan first' })).toBeVisible();
    expect(screen.getByTitle(BRANCH)).toHaveTextContent(picked);
  });

  it('sends the permission picked on Home', async () => {
    const user = userEvent.setup();
    const { router } = await open('/');
    await user.click(within(await region()).getByTitle(PERMISSION));
    const pop = within(await screen.findByRole('dialog', { name: PERMISSION }));
    await user.click(pop.getByRole('button', { name: /Ask first/ }));
    await user.type(await input(), 'Careful{Enter}');
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toMatchObject({ autonomy: 'ask' });
    // The permission is not a sticky pick: the Threads composer keeps its default.
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/threads\/TH-\d+$/);
    });
    await go(router, '/threads');
    await screen.findByRole('textbox', { name: COMPOSER });
    expect(await screen.findByTitle(PERMISSION)).toHaveTextContent('Full access');
  });

  it('shows a 422 on a field Home does not show under the box, with Open in Threads carrying the text', async () => {
    server.use(
      http.post('/api/v1/threads', () =>
        problem(422, 'validation_failed', 'Invalid request', {
          detail: 'This project was archived.',
          errors: [{ pointer: '/project', code: 'invalid', message: 'This project was archived.' }],
        }),
      ),
    );
    const user = userEvent.setup();
    const { router } = await open('/');
    await user.type(await input(), 'Draft the release notes{Enter}');
    const box = await region();
    const alert = await screen.findByText('This project was archived.');
    expect(box.contains(alert)).toBe(false);
    expect(alert.closest('[role="alert"]')).not.toBeNull();
    expect(await input()).toHaveValue('Draft the release notes');
    await user.click(screen.getByRole('button', { name: 'Open in Threads' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/threads');
    });
    expect(await screen.findByRole('textbox', { name: 'Message for a new thread' })).toHaveValue(
      'Draft the release notes',
    );
  });

  it('shows a 422 on a chip it shows under that chip', async () => {
    server.use(
      http.post('/api/v1/threads', () =>
        problem(422, 'validation_failed', 'Invalid request', {
          errors: [{ pointer: '/model', code: 'invalid', message: 'That model is not available.' }],
        }),
      ),
    );
    const user = userEvent.setup();
    await open('/');
    await user.type(await input(), 'Go{Enter}');
    const box = await region();
    const alert = await within(box).findByText('That model is not available.');
    expect(alert).toHaveAttribute('role', 'alert');
    expect(screen.queryByRole('button', { name: 'Open in Threads' })).toBeNull();
  });

  it('shows a refused start as a line under the box and keeps the message', async () => {
    mockThreads.failWrites = { status: 503, times: 1, detail: 'Agents are paused for now.' };
    const user = userEvent.setup();
    await open('/');
    await user.type(await input(), 'Try me{Enter}');
    expect(await screen.findByText('Agents are paused for now.')).toBeVisible();
    expect(await input()).toHaveValue('Try me');
  });

  it('says why the thread would wait (the capacity note)', async () => {
    // Busy, not disabled: since OS5b-1 a disabled account is not connected, so Home starts Codex.
    for (const b of mockThreads.buckets.values())
      if (b.label.startsWith('claude')) b.status = 'cooling';
    mockThreads.queueReason = 'capacity';
    await open('/');
    const note = await screen.findByText(
      'All machines are busy; the thread starts when one frees up.',
    );
    expect(note.closest('[role="status"]')).not.toBeNull();
    expect((await region()).contains(note)).toBe(false);
  });

  // Owner report 2026-12-19: on a local model Home said the agent's line ("OpenCode is not
  // available."), which is about its API keys. A model of this computer needs none (OS5d-1 D3), so
  // Home reads the model's own line, as the Threads composer does.
  it('reads the chosen model’s own capacity line: a model on this computer needs no key', async () => {
    seedMockLocalModels();
    const user = userEvent.setup();
    await open('/');
    const machine = await openChip(user, MACHINE);
    await user.click(machine.getByRole('button', { name: /Worktree/ }));
    const model = await openChip(user, MODEL);
    await user.click(model.getByRole('tab', { name: 'OpenCode' }));
    await user.click(await model.findByRole('option', { name: /qwen3\.8:27b/ }));
    expect(within(await region()).getByTitle(MODEL)).toHaveTextContent('qwen3.8:27b');
    // OpenCode's own line is about its API keys: none is connected, so it would queue.
    expect(
      screen.queryByText(/All machines are busy|No OpenCode account|not available/),
    ).toBeNull();
  });

  it('stays on Home when no agent is connected: the model chip reads Select model', async () => {
    // Not connected is not *not enabled* (OS5b-1): the box stays, as the Threads composer does.
    for (const b of mockThreads.buckets.values()) b.credential = null;
    await open('/');
    const box = await region();
    expect(await within(box).findByTitle(MODEL)).toHaveTextContent('Select model');
    expect(within(box).getByRole('textbox', { name: 'Describe the work' })).toBeVisible();
  });

  it('opens the machine chip and sends nothing when a runner must be picked', async () => {
    mockThreads.runnerChoice.instanceDefault = null;
    const user = userEvent.setup();
    await open('/');
    await user.type(await input(), 'Go{Enter}');
    expect(await screen.findByRole('dialog', { name: MACHINE })).toBeVisible();
    expect(await screen.findByText('Pick a runner.')).toBeVisible();
    expect(posts()).toHaveLength(0);
  });
});

describe('Start a thread when the options fail', () => {
  const failOptions = () => {
    server.use(
      http.get('/api/v1/threads/options', () => problem(503, 'unavailable', 'Try again later')),
    );
  };
  const refetchOptions = () =>
    act(async () => {
      await queryClient
        .refetchQueries({ queryKey: ['threads', 'aux', 'options'] })
        .catch(() => undefined);
    });

  it('keeps the box, its text, pills and picks when a refresh of the options fails, and after', async () => {
    const user = userEvent.setup();
    await open('/');
    await user.type(await input(), 'Keep this draft ');
    await pill(user, 'growth', 'M-41');
    const model = await openChip(user, MODEL);
    await user.click(model.getByRole('option', { name: /Sonnet 5\.5/ }));
    failOptions();
    await refetchOptions();
    await waitFor(() => {
      expect(queryClient.getQueryState(['threads', 'aux', 'options'])?.status).toBe('error');
    });
    expect(await input()).toHaveValue('Keep this draft ');
    const box = await region();
    expect(within(box).getByText('M-41')).toBeVisible();
    expect(within(box).getByTitle(MODEL)).toHaveTextContent('Sonnet 5.5');
    server.resetHandlers();
    await refetchOptions();
    expect(await input()).toHaveValue('Keep this draft ');
    expect(within(await region()).getByText('M-41')).toBeVisible();
    expect(within(await region()).getByTitle(MODEL)).toHaveTextContent('Sonnet 5.5');
  });

  it('says so with Retry when the options cannot be read at all, and Retry brings the box', async () => {
    failOptions();
    const user = userEvent.setup();
    await open('/');
    const box = await screen.findByText("Couldn't load the box");
    expect(box.closest('[role="alert"]')).not.toBeNull();
    expect(screen.queryByRole('textbox', { name: 'Describe the work' })).toBeNull();
    server.resetHandlers();
    await user.click(
      within(box.closest('[data-home-box]') as HTMLElement).getByRole('button', { name: 'Retry' }),
    );
    expect(await input()).toBeVisible();
  });
});

describe('Start a thread availability (THR-FR-142, plan E13)', () => {
  /** Home has mounted and the box has stopped waiting for the options. */
  const settled = async () => {
    await screen.findByRole('region', { name: 'Needs you' });
    await waitFor(() => {
      expect(document.querySelector('[data-home-box] [role="status"]')).toBeNull();
    });
  };

  it('is not offered to a guest in a project that binds repos', async () => {
    await open('/', { user: 2 });
    await settled();
    expect(screen.queryByRole('textbox', { name: 'Describe the work' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Send' })).toBeNull();
  });

  it('is offered to a guest in a project that binds no repos', async () => {
    const acme = [...mockThreads.projects.values()].find((p) => p.name === 'Acme');
    if (!acme) throw new Error('fixture project missing');
    acme.repos = [];
    await open('/', { user: 2 });
    expect(await input()).toBeVisible();
  });
});
