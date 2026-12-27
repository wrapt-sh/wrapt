import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http } from 'msw';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { clearClientState } from '@/data/session';
import { MOCK_USERS } from '@/mocks/fixtures';
import { problem } from '@/mocks/http';
import { resetMockProjects, seedMockupProjects } from '@/mocks/projects';
import { mockTasks, resetMockTasks } from '@/mocks/tasks';
import { mockThreads, projectBySlug, seedMockThread } from '@/mocks/threads';
import { MAYA, Script } from '@/mocks/threads-fixtures';
import {
  getProjectsState,
  initProjects,
  resetProjects,
  setCommittedSlug,
} from '@/shell/projects/store';
import { mockBootstrap } from '@/shell/mocks/user';
import { runAxe } from '@/test/axe';
import { open, server, setupThreadsWorld } from './harness';

/*
 * The agents of a task (PRD-01 TSK-FR-44): its threads as rows, and the field that starts another
 * one with the task linked. Tasks shows it through its `Agents` slot; this is the real route tree.
 */
setupThreadsWorld();

const TASK = 'T-205';
const URL_OF_TASK = `/tasks?peek=${TASK}`;
const MODEL = 'Agent, model and reasoning';
const MACHINE = 'Where the thread runs';

beforeEach(() => {
  initProjects({
    ...mockBootstrap,
    isolation: false,
    projects: [{ id: 'p-default', slug: 'default', name: 'Default', role: 'member', modules: [] }],
  });
});
afterEach(async () => {
  server.resetHandlers();
  resetMockTasks();
  resetMockProjects();
  await clearClientState();
  resetProjects();
});

/** The drawer, Tasks and the box are lazy: the first test of the file waits for all three. */
const SLOW = { timeout: 10_000 };
const box = () => screen.findByRole('region', { name: 'Agent threads' }, SLOW);
const field = () => screen.findByRole('textbox', { name: `Ask an agent to work on ${TASK}` }, SLOW);
const start = async () => within(await box()).getByRole('button', { name: /^Start/ });
const posts = () =>
  mockThreads.writes.filter((w) => w.method === 'POST' && w.path === '/api/v1/threads');
const rows = async () =>
  within(await within(await box()).findByRole('list', { name: 'Threads on this task' }))
    .getAllByRole('listitem')
    .map((row) => /Open (TH-\d+)/.exec(row.textContent)?.[1]);

/** Threads on the task: newest first, TH-`first` is the oldest. */
function seedThreads(count: number, first = 100): void {
  for (let n = 0; n < count; n++)
    seedMockThread({
      number: first + n,
      title: `Fictional thread ${String(first + n)}`,
      goal: 'Fictional goal',
      agent: n % 2 ? 'codex' : 'claude',
      model: n % 2 ? 'gpt-6-astra' : 'claude-opus-5-5',
      owner: MAYA,
      status: 'done',
      createdMin: 2000 - n,
      endedMin: 1000,
      task: { ref: TASK, title: 'Quality Check', chip_state: 'in_progress' },
      size: '4x16',
      repos: [['acme-app', 'main']],
      autonomy: 'autonomous',
      script: new Script().user('Fictional goal', MAYA, 0),
    });
}
/** Leaves the task without a thread. */
function withoutThreads(): void {
  for (const [key, record] of mockThreads.threads)
    if (record.thread.task?.ref === TASK) mockThreads.threads.delete(key);
}

describe("A task's threads", { timeout: 15_000 }, () => {
  it('shows each one with its agent, status, title and a way to open it, and only this task’s', async () => {
    withoutThreads();
    seedThreads(2);
    const { router } = await open(URL_OF_TASK);
    expect(await rows()).toEqual(['TH-101', 'TH-100']);
    const region = within(await box());
    expect(region.getByText('2')).toBeVisible();
    expect(region.getByText(/^Codex · Done ·/)).toBeVisible();
    expect(region.getByText(/^Claude Code · Done ·/)).toBeVisible();
    expect(region.getByRole('link', { name: 'Fictional thread 101' })).toBeVisible();
    expect(await runAxe(await box())).toEqual([]);
    await userEvent.setup().click(region.getByRole('link', { name: 'Open TH-101' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/threads/TH-101');
    });
  });

  it('shows four threads as they are', async () => {
    withoutThreads();
    seedThreads(4);
    await open(URL_OF_TASK);
    expect(await rows()).toHaveLength(4);
    expect(within(await box()).queryByRole('button', { name: /^Show/ })).toBeNull();
  });

  it('cuts five to three and says how many are left', async () => {
    withoutThreads();
    seedThreads(5);
    await open(URL_OF_TASK);
    const more = await within(await box()).findByRole('button', { name: 'Show 2 more' });
    expect(await rows()).toEqual(['TH-104', 'TH-103', 'TH-102']);
    await userEvent.setup().click(more);
    expect(await rows()).toHaveLength(5);
  });

  it('reads the pages after the first on request, and counts only when every page is read', async () => {
    withoutThreads();
    seedThreads(52);
    await open(URL_OF_TASK);
    const user = userEvent.setup();
    const region = within(await box());
    await user.click(await region.findByRole('button', { name: 'Show more' }));
    expect(await rows()).toHaveLength(50);
    expect(region.queryByText('52')).toBeNull();
    await user.click(region.getByRole('button', { name: 'Show more' }));
    await waitFor(async () => {
      expect(await rows()).toHaveLength(52);
    });
    expect(region.getByText('52')).toBeVisible();
    expect(region.queryByRole('button', { name: /^Show/ })).toBeNull();
  });

  it('loses none of them when a thread starts while later pages are open', async () => {
    withoutThreads();
    seedThreads(52);
    await open(URL_OF_TASK);
    const user = userEvent.setup();
    const region = within(await box());
    await user.click(await region.findByRole('button', { name: 'Show more' }));
    await user.click(region.getByRole('button', { name: 'Show more' }));
    await waitFor(async () => {
      expect(await rows()).toHaveLength(52);
    });
    // The new row moves the end of the first page, and the second page starts after it.
    await user.type(await field(), 'One more{Enter}');
    await region.findByText(/^Started TH-\d+$/);
    await waitFor(async () => {
      expect(await rows()).toHaveLength(53);
    });
    expect(new Set(await rows()).size).toBe(53);
    expect(region.getByText('53')).toBeVisible();
  });

  it('says when they could not be read, and Retry reads them again', async () => {
    withoutThreads();
    seedThreads(1);
    server.use(
      http.get('/api/v1/threads', () => problem(500, 'internal', 'Fictional failure'), {
        once: true,
      }),
    );
    await open(URL_OF_TASK);
    const alert = await within(await box()).findByRole('alert');
    expect(alert).toHaveTextContent('Could not read the threads.');
    await userEvent.setup().click(within(alert).getByRole('button', { name: 'Retry' }));
    expect(await rows()).toEqual(['TH-100']);
  });
});

describe('Starting a thread from a task', { timeout: 15_000 }, () => {
  it('sends the words with the task linked, stays on the task and shows the new thread', async () => {
    withoutThreads();
    const { router } = await open(URL_OF_TASK);
    const user = userEvent.setup();
    const input = await field();
    expect(within(await box()).queryByRole('list')).toBeNull();
    await user.type(input, 'List the failing tests');
    await user.click(await start());
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toMatchObject({
      message: 'List the failing tests',
      task: TASK,
      project: 'default',
    });
    // What the box does not show takes the server's default.
    expect(posts()[0]?.body).not.toHaveProperty('repos');
    expect(posts()[0]?.body).not.toHaveProperty('context');
    expect(posts()[0]?.idempotencyKey).toBeTruthy();
    expect(await within(await box()).findByText(/^Started TH-\d+$/)).toBeInTheDocument();
    await waitFor(async () => {
      expect(await rows()).toHaveLength(1);
    });
    expect(input).toHaveValue('');
    expect(input).toHaveFocus();
    expect(router.state.location.pathname).toBe('/tasks');
    expect(router.state.location.search.peek).toBe(TASK);
  });

  it('starts with the button alone, but not with Enter in an empty field', async () => {
    await open(URL_OF_TASK);
    const user = userEvent.setup();
    await user.click(await field());
    await user.keyboard('{Enter}');
    expect(posts()).toHaveLength(0);
    await user.click(await start());
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toMatchObject({ message: `Work on [[${TASK}]].`, task: TASK });
  });

  it('sends with Enter and breaks the line with Shift+Enter', async () => {
    await open(URL_OF_TASK);
    const user = userEvent.setup();
    await user.type(await field(), 'One{Shift>}{Enter}{/Shift}Two{Enter}');
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toMatchObject({ message: 'One\nTwo' });
  });

  it('makes two threads of two starts with the same words', async () => {
    await open(URL_OF_TASK);
    const user = userEvent.setup();
    for (const count of [1, 2]) {
      await user.type(await field(), 'Try it again{Enter}');
      await waitFor(() => {
        expect(posts()).toHaveLength(count);
      });
      await waitFor(async () => {
        expect(await field()).toHaveValue('');
      });
    }
    const [first, second] = posts();
    expect(first?.body).toEqual(second?.body);
    expect(first?.idempotencyKey).not.toBe(second?.idempotencyKey);
  });

  it('makes one thread when the answer got lost and the same words are sent again', async () => {
    withoutThreads();
    await open(URL_OF_TASK);
    const user = userEvent.setup();
    mockThreads.dropResponses = 1;
    await user.type(await field(), 'Only once{Enter}');
    const alert = await within(await box()).findByRole('alert');
    expect(alert).toBeVisible();
    expect(await field()).toHaveValue('Only once');
    await user.click(await start());
    await within(await box()).findByText(/^Started TH-\d+$/);
    const keys = posts().map((write) => write.idempotencyKey);
    expect(keys).toHaveLength(2);
    expect(new Set(keys).size).toBe(1);
    await waitFor(async () => {
      expect(await rows()).toHaveLength(1);
    });
  });

  it('keeps the words of a refused start and says why', async () => {
    mockThreads.failWrites = { status: 503, times: 1 };
    await open(URL_OF_TASK);
    const user = userEvent.setup();
    await user.type(await field(), 'Not now{Enter}');
    expect(await within(await box()).findByRole('alert')).toBeVisible();
    expect(await field()).toHaveValue('Not now');
  });

  it('picks the model and the machine, and shows the project’s repositories as a fact', async () => {
    await open(URL_OF_TASK);
    const region = within(await box());
    expect(await region.findByTitle(MODEL)).toHaveTextContent('Opus 5.5');
    expect(region.getByTitle(MACHINE)).toHaveTextContent('lab-docker');
    expect(region.getByTitle(/^The thread checks out /)).toHaveTextContent('acme-app');
    expect(region.queryByRole('button', { name: /acme-app/ })).toBeNull();
    const user = userEvent.setup();
    // Escape closes the menu and not the drawer under it.
    await user.click(region.getByTitle(MODEL));
    await screen.findByRole('dialog', { name: MODEL });
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: MODEL })).toBeNull();
    });
    await user.click(region.getByTitle(MODEL));
    const menu = within(await screen.findByRole('dialog', { name: MODEL }));
    await user.click(await menu.findByRole('option', { name: /Sonnet 5\.5/ }));
    await user.type(await field(), 'With the other model{Enter}');
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toMatchObject({ model: 'claude-sonnet-5-5' });
  });

  it('keeps unsent words for the task when the drawer closes, and for that task only', async () => {
    const { router } = await open(URL_OF_TASK);
    const user = userEvent.setup();
    await user.type(await field(), 'Half a thought');
    await router.navigate({ to: '/tasks', search: {} } as never);
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    // The page of another task: this world's shell resolves only its own few refs for a drawer.
    await router.navigate({ to: '/tasks/$key', params: { key: 'T-1' } } as never);
    expect(await screen.findByRole('textbox', { name: 'Ask an agent to work on T-1' })).toHaveValue(
      '',
    );
    await router.navigate({ to: '/tasks', search: { peek: TASK } } as never);
    expect(await field()).toHaveValue('Half a thought');
  });

  it('carries the words and the task to the Threads composer', async () => {
    const { router } = await open(URL_OF_TASK);
    const user = userEvent.setup();
    await user.type(await field(), 'With a plan first');
    await user.click(within(await box()).getByRole('button', { name: 'More options in Threads' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/threads');
    });
    expect(await screen.findByRole('textbox', { name: 'Message for a new thread' })).toHaveValue(
      'With a plan first',
    );
    expect((await screen.findAllByText(TASK)).length).toBeGreaterThan(0);
    expect(posts()).toHaveLength(0);
  });
});

describe('A task of another project', { timeout: 15_000 }, () => {
  const project = (slug: string) => ({
    id: `p-${slug}`,
    slug,
    name: slug,
    role: 'member' as const,
    modules: [],
  });
  beforeEach(() => {
    seedMockupProjects();
    initProjects({
      ...mockBootstrap,
      isolation: true,
      projects: [project('default'), project('halcyon')],
    });
    setCommittedSlug('default');
    withoutThreads();
    seedThreads(2);
    const task = mockTasks.items.get(TASK);
    if (!task) throw new Error('Missing task');
    task.project = { id: 'p-halcyon', slug: 'halcyon', name: 'Halcyon' };
    // One of its threads is in its own project, the other where somebody started it.
    for (const [key, slug] of [
      ['TH-100', 'halcyon'],
      ['TH-101', 'default'],
    ] as const) {
      const record = mockThreads.threads.get(key);
      const home = projectBySlug(slug);
      if (!record || !home) throw new Error('Missing thread or project');
      record.thread.project = { id: home.id, slug, name: home.name };
    }
  });

  it('lists the threads of every project and starts one in its own', async () => {
    await open(`/default${URL_OF_TASK}`);
    expect(await rows()).toEqual(['TH-101', 'TH-100']);
    const region = within(await box());
    expect(region.getByTitle(/^The thread checks out /)).toHaveAttribute(
      'title',
      'The thread checks out acme-website, acme-promo',
    );
    await userEvent.setup().type(await field(), 'In the right place{Enter}');
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toMatchObject({ task: TASK, project: 'halcyon' });
    expect(getProjectsState().committedSlug).toBe('default');
  });

  it('leaves the unsent draft of the current project’s composer as it is', async () => {
    const { router } = await open('/default/threads?task=T-1&title=Fictional%20draft');
    const composer = () => screen.findByRole('textbox', { name: 'Message for a new thread' }, SLOW);
    await composer();
    expect(await screen.findByText('Fictional draft')).toBeVisible();
    await router.navigate({ to: '/tasks', search: { peek: TASK } } as never);
    await userEvent.setup().type(await field(), 'In the right place{Enter}');
    await within(await box()).findByText(/^Started TH-\d+$/);
    await router.navigate({ to: '/threads', search: {} } as never);
    await composer();
    expect(screen.getByText('Fictional draft')).toBeVisible();
  });

  it('goes to a thread, and to the Threads composer, in their own project', async () => {
    const { router } = await open(`/default${URL_OF_TASK}`);
    // The ref route finds the project of the thread and commits it.
    expect(await within(await box()).findByRole('link', { name: 'Open TH-100' })).toHaveAttribute(
      'href',
      '/r/TH-100',
    );
    const user = userEvent.setup();
    await user.type(await field(), 'With a plan first');
    await user.click(within(await box()).getByRole('button', { name: 'More options in Threads' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/threads');
    });
    await waitFor(() => {
      expect(getProjectsState().committedSlug).toBe('halcyon');
    });
    expect(await screen.findByRole('textbox', { name: 'Message for a new thread' })).toHaveValue(
      'With a plan first',
    );
  });
});

describe('Who may start a thread from a task', { timeout: 15_000 }, () => {
  it('shows a guest no field, and nothing at all without a thread to see', async () => {
    withoutThreads();
    const guest = 2;
    mockTasks.items.get(TASK)?.principals.push(MOCK_USERS[guest]?.user.id ?? '');
    await open(`/tasks/${TASK}`, { user: guest });
    await screen.findByRole('region', { name: `Task ${TASK}` });
    await screen.findByRole('button', { name: 'Edit description' });
    await waitFor(() => {
      expect(screen.queryByRole('status', { name: 'Loading agents' })).toBeNull();
    });
    expect(screen.queryByRole('region', { name: 'Agent threads' })).toBeNull();
  });
});
