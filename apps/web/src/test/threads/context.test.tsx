import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockThreads } from '@/mocks/threads';
import { open, setupThreadsWorld } from './harness';

/*
 * The Info panel (threads-ux-v2 D12, mockup `.ctx`): hidden until `?info=1`, then the sections in
 * the mockup's order, references, members, pull requests and usage. No account, no company data
 * sources, no pool.
 */
setupThreadsWorld();

const TOM_INDEX = 1;
const TOM = MOCK_USERS[1]?.user.id ?? '';

const PROJECT = {
  id: '0192f3a0-0000-7000-8000-00000000e001',
  name: 'Acme app',
  slug: 'acme-app',
};

const openInfo = (key: string, session?: { user: number }) =>
  open(`/threads/${key}?info=1`, session);
const pane = async () => {
  const aside = await screen.findByRole('complementary', { name: 'Thread info' });
  await within(aside).findByRole('heading', { name: 'Machine' });
  return aside;
};
const section = async (name: string) => {
  const heading = within(await pane()).getByRole('heading', { name });
  return within(heading.closest('section') as HTMLElement);
};
const record = (key: string) => {
  const rec = mockThreads.threads.get(key);
  if (!rec) throw new Error(`fixture ${key}`);
  return rec.thread;
};

describe('the panel', () => {
  it('is hidden until ?info=1 opens it', async () => {
    await open('/threads/TH-1');
    await screen.findByRole('region', { name: 'Conversation' });
    expect(screen.queryByRole('complementary', { name: 'Thread info' })).toBeNull();
  });

  it('opens with a header and a close button', async () => {
    await openInfo('TH-1');
    const aside = await pane();
    expect(within(aside).getByRole('heading', { name: 'Info' })).toBeVisible();
    expect(within(aside).getByRole('button', { name: 'Close info' })).toBeVisible();
  });

  it('lists the sections in the mockup order', async () => {
    record('TH-1').project = PROJECT;
    await openInfo('TH-1');
    const names = within(await pane())
      .getAllByRole('heading', { level: 3 })
      .map((h) => h.textContent);
    expect(names).toEqual([
      'Info',
      'Task',
      'Project',
      'Agent',
      'Machine',
      'Wrapt',
      'Context',
      'Members',
      'Pull requests',
      'Usage',
    ]);
  });

  it('has no Account row, no company data, no sources and no pool', async () => {
    await openInfo('TH-1');
    const aside = await pane();
    for (const name of ['Company data', 'Account pool', 'Repos'])
      expect(within(aside).queryByRole('heading', { name })).toBeNull();
    expect(within(aside).queryByText('Account')).toBeNull();
    expect(within(aside).queryByText('claude-pool-02')).toBeNull();
    expect(within(aside).queryByRole('switch')).toBeNull();
    expect(within(aside).queryByText(/read company data/)).toBeNull();
  });
});

describe('the sections', () => {
  it('shows the task chip, its state and the machine', async () => {
    await openInfo('TH-1');
    const task = await section('Task');
    expect(task.getByText('T-205')).toBeVisible();
    expect(task.getByText(/Started by/)).toBeVisible();
    const machine = await section('Machine');
    expect(machine.getByText('vm-7f2c · fra1')).toBeVisible();
    expect(machine.getByText('8 vCPU · 32 GB')).toBeVisible();
  });

  it('says so for a thread with no task and no machine yet', async () => {
    record('TH-9').task = null;
    await openInfo('TH-9');
    expect((await section('Task')).getByText('No linked task')).toBeVisible();
    expect((await section('Machine')).getByText('Not started')).toBeVisible();
  });

  it('shows the project name with its repos and branches', async () => {
    record('TH-1').project = PROJECT;
    await openInfo('TH-1');
    const project = await section('Project');
    expect(project.getByText('Acme app')).toBeVisible();
    expect(project.getByText('acme-app')).toBeVisible();
    expect(project.getByText('feat/qc-pr-comment')).toBeVisible();
  });

  it('says "No project" for a thread without one', async () => {
    const t = record('TH-2');
    t.project = null;
    t.repos = [];
    await openInfo('TH-2');
    const project = await section('Project');
    expect(project.getByText('No project')).toBeVisible();
  });

  it('shows the loop that started the thread', async () => {
    await openInfo('TH-5');
    const loop = await section('Started by a loop');
    expect(loop.getByText('L-3')).toBeVisible();
    expect(loop.getByText('Weekly product digest')).toBeVisible();
  });

  it('shows the mockup’s skills and tools for TH-1 in the dev mock', async () => {
    await openInfo('TH-1');
    const wrapt = await section('Wrapt');
    for (const skill of ['wrapt-context', 'wrapt-writes', 'campaigns-plan'])
      expect(wrapt.getByText(skill)).toBeVisible();
    expect(
      wrapt.getByText('Claude Code, Codex and OpenCode · acme CLI 0.31 · wrapt MCP server'),
    ).toBeVisible();
  });

  it('lists the library skills with their pinned versions, then the built-ins (ADR-0094)', async () => {
    await openInfo('TH-1');
    const wrapt = await section('Wrapt');
    expect(wrapt.getByText('release-notes v3')).toBeVisible();
    expect(wrapt.getByText('pr-checklist v2')).toBeVisible();
    expect(wrapt.getByText('Built-in, listed on the thread')).toBeVisible();
    expect(wrapt.getByText('wrapt-context')).toBeVisible();
    // Names, never ids.
    expect(wrapt.queryByText(/[0-9a-f]{8}-[0-9a-f]{4}/)).toBeNull();
  });

  it('dims the built-ins a project does not list, and says there are no library skills', async () => {
    record('TH-1').skills = [];
    await openInfo('TH-1');
    const wrapt = await section('Wrapt');
    expect(wrapt.getByText('No library skills')).toBeVisible();
    expect(wrapt.getByText('Built-in skills are not listed (still installed)')).toBeVisible();
    expect(wrapt.getByText('wrapt-context')).toHaveClass('opacity-55');
  });

  it('leaves out the Wrapt section until the server sends it', async () => {
    await openInfo('TH-2');
    await pane();
    expect(screen.queryByRole('heading', { name: 'Wrapt' })).toBeNull();
  });

  it('shows the Wrapt section when it is present', async () => {
    // An older thread: the server sent the image's skills but no per-thread skill list.
    delete record('TH-1').skills;
    record('TH-1').harness = {
      skills: ['acme-intent'],
      tools: ['acme 0.31', 'wrapt MCP server'],
    };
    await openInfo('TH-1');
    const wrapt = await section('Wrapt');
    expect(wrapt.getByText('acme-intent')).toBeVisible();
    expect(
      wrapt.getByText('Claude Code, Codex and OpenCode · acme 0.31 · wrapt MCP server'),
    ).toBeVisible();
  });

  it('links the pull requests with their state, failed checks as Checks failed', async () => {
    await openInfo('TH-1');
    const prs = await section('Pull requests');
    const link = prs.getByRole('link', { name: 'acme-app#412' });
    expect(link).toHaveAttribute('href', expect.stringContaining('/pull/412'));
    expect(prs.getByText('Checks failed')).toBeVisible();
  });
});

describe('usage', () => {
  it('shows tokens per model and machine time, no windows and no dollars', async () => {
    await openInfo('TH-1');
    const usage = await section('Usage');
    expect(usage.getByText('claude-opus-5-5')).toBeVisible();
    expect(usage.getByText(/Input 182k|Input 182\.4k/)).toBeVisible();
    expect(usage.getByText('1 h 32 min')).toBeVisible();
    expect(usage.queryByRole('meter')).toBeNull();
    expect(usage.queryByText(/window|Weekly limit|No account yet/i)).toBeNull();
    expect(await pane()).not.toHaveTextContent('$');
  });
});

describe('context references', () => {
  it('removes a reference', async () => {
    const user = userEvent.setup();
    await openInfo('TH-1');
    const refs = await section('Context');
    expect(refs.getByText('The request')).toBeVisible();
    await user.click(refs.getByRole('button', { name: 'Remove M-40' }));
    await waitFor(() => {
      expect(refs.queryByText('The request')).toBeNull();
    });
    expect(record('TH-1').context.map((c) => c.entity.ref)).toEqual(['N-9']);
  });

  it('adds a reference with a note from the picker', async () => {
    const user = userEvent.setup();
    await openInfo('TH-2');
    const refs = await section('Context');
    await user.click(refs.getByRole('button', { name: 'Add context' }));
    await user.type(refs.getByRole('combobox', { name: 'Search for a reference' }), 'Quality');
    await user.click(await refs.findByRole('option', { name: /T-205/ }));
    await user.type(refs.getByLabelText('Note'), 'Start here');
    await user.click(refs.getByRole('button', { name: 'Add' }));
    await waitFor(() => {
      expect(record('TH-2').context.map((c) => [c.entity.ref, c.note])).toContainEqual([
        'T-205',
        'Start here',
      ]);
    });
    expect(await refs.findByText('Start here')).toBeVisible();
  });

  it('is read-only on a finished thread', async () => {
    await openInfo('TH-3');
    const refs = await section('Context');
    expect(refs.queryByRole('button', { name: 'Add context' })).toBeNull();
  });
});

describe('members', () => {
  it('shows names and roles, never ids', async () => {
    await openInfo('TH-1');
    const members = await section('Members');
    expect(await members.findByText('Maya Lind')).toBeVisible();
    expect(await members.findByText('Tom Becker')).toBeVisible();
    expect(members.getByText('Owner')).toBeVisible();
    expect(members.getByText('Collaborator')).toBeVisible();
    expect(await pane()).not.toHaveTextContent('0192f3a0');
  });

  it('lets the owner remove a person', async () => {
    const user = userEvent.setup();
    await openInfo('TH-1');
    const members = await section('Members');
    await user.click(await members.findByRole('button', { name: 'Remove Tom Becker' }));
    await waitFor(() => {
      expect(record('TH-1').members.some((m) => m.user_id === TOM)).toBe(false);
    });
  });

  it('lets the owner add a person with a role', async () => {
    const user = userEvent.setup();
    await openInfo('TH-2');
    const members = await section('Members');
    await user.click(members.getByRole('button', { name: 'Add person' }));
    await user.click(await screen.findByRole('combobox', { name: 'Person' }));
    await user.click(await screen.findByRole('option', { name: /Maya Lind/ }));
    await user.click(members.getByRole('button', { name: 'Add' }));
    await waitFor(() => {
      expect(record('TH-2').members.map((m) => [m.user_id, m.role])).toContainEqual([
        MOCK_USERS[0]?.user.id,
        'collaborator',
      ]);
    });
  });

  it('shows no member controls to a collaborator', async () => {
    await openInfo('TH-1', { user: TOM_INDEX });
    const members = await section('Members');
    expect(members.queryByRole('button', { name: 'Add person' })).toBeNull();
    expect(members.queryByRole('button', { name: /^Remove/ })).toBeNull();
  });
});
