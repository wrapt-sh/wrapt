import { act, cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { takeNotifications } from '@/data/notify';
import { MOCK_USERS } from '@/mocks/fixtures';
import { commitChange } from '@/mocks/realtime';
import { completeMockTurn, failMockSwitch, mockThreads, setMockDriver } from '@/mocks/threads';
import { http, HttpResponse } from 'msw';
import { deferred } from '../data-layer';
import { open, server, setupThreadsWorld, startRealtime } from './harness';

/*
 * The conversation header and the lifecycle actions (AG6b C2): agent mark, title, pill, Chat |
 * Console, the Context button, the overflow menu per status and role, the dialogs, the handover
 * banner, a stale version, and the keyboard.
 */
setupThreadsWorld();

const MAYA = MOCK_USERS[0]?.user.id ?? '';
const TOM = MOCK_USERS[1]?.user.id ?? '';
const TOM_INDEX = 1;
const INES_INDEX = 3;

const header = async () => (await screen.findByRole('heading', { level: 2 })).closest('header');
const menuButton = () => screen.findByRole('button', { name: 'Thread actions' });
/** The lifecycle items; Info is always first (asserted once, below) and left out here. */
const menuItems = async (user: ReturnType<typeof userEvent.setup>) => {
  await user.click(await menuButton());
  const items = (await screen.findAllByRole('menuitem')).map((item) => item.textContent);
  expect(items[0]).toBe('Info');
  return items.slice(1);
};
const infoPanel = () => screen.queryByRole('complementary', { name: 'Thread info' });
const lastWrite = () => mockThreads.writes.at(-1);
const pillOf = async (text: string) => {
  const head = await header();
  if (!head) throw new Error('no header');
  return within(head).findByText(text);
};
const pending = (key: string, from: string, to: string) => {
  const rec = mockThreads.threads.get(key);
  if (!rec) throw new Error(`fixture ${key}`);
  rec.thread.handover = {
    id: '0192f3a0-0000-7000-8000-00000000d401',
    from_user: from,
    to_user: to,
    phase: 'requested',
    requested_at: '2026-10-25T13:00:00.000Z',
  };
};

describe('the header', () => {
  it('shows the agent mark, the title and the pill', async () => {
    await open('/threads/TH-1');
    const head = await header();
    if (!head) throw new Error('no header');
    expect(within(head).getByRole('img', { name: 'Claude Code' })).toBeVisible();
    expect(
      within(head).getByRole('heading', {
        level: 2,
        name: 'Quality Check: failing tests in PR comment',
      }),
    ).toBeVisible();
    expect(within(head).getByText('Working')).toBeVisible();
  });

  it('shows the Codex mark', async () => {
    await open('/threads/TH-2');
    const head = await header();
    expect(within(head as HTMLElement).getByRole('img', { name: 'Codex' })).toBeVisible();
  });

  it.each([
    ['TH-1', 'Working'],
    ['TH-2', 'Idle'],
    ['TH-8', 'Starting'],
    ['TH-9', 'Queued'],
    ['TH-10', 'Suspended'],
    ['TH-3', 'Done'],
    ['TH-7', 'Failed'],
  ])('labels %s %s', async (key, label) => {
    await open(`/threads/${key}`);
    expect(await pillOf(label)).toBeVisible();
  });

  it('keeps Idle for an idle thread that waits for capacity (THR-FR-100)', async () => {
    const rec = mockThreads.threads.get('TH-2');
    if (!rec) throw new Error('fixture');
    rec.thread.pill = 'idle';
    rec.thread.waiting_reason = 'capacity';
    await open('/threads/TH-2');
    expect(await pillOf('Idle')).toBeVisible();
    const head = await header();
    if (!head) throw new Error('no header');
    expect(within(head).queryByText('Waiting for capacity')).toBeNull();
  });
});

describe('Chat | Console', () => {
  it('starts on Chat and writes ?mode', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads/TH-1');
    const group = await screen.findByRole('group', { name: 'View' });
    expect(within(group).getByRole('button', { name: 'Chat' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    await user.click(within(group).getByRole('button', { name: 'Console' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ mode: 'console' });
    });
    expect(within(group).getByRole('button', { name: 'Console' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    await user.click(within(group).getByRole('button', { name: 'Chat' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ mode: 'chat' });
    });
  });

  it('reads ?mode on load and keeps it when another thread is opened', async () => {
    const user = userEvent.setup();
    // Tom collaborates on TH-1: for anyone but the owner the view is theirs alone (OS5c-3 D1).
    const { router } = await open('/threads/TH-1?mode=console', { user: TOM_INDEX });
    const group = await screen.findByRole('group', { name: 'View' });
    expect(within(group).getByRole('button', { name: 'Console' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    await user.click(await screen.findByRole('link', { name: /Interim read/ }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/threads/TH-2');
    });
    expect(router.state.location.search).toMatchObject({ mode: 'console' });
  });
});

/*
 * OS5c-3 D1: the owner's Chat | Console is the handoff; anyone else's only changes what they watch.
 */
describe('the switch is the handoff', () => {
  afterEach(() => {
    server.resetHandlers();
  });
  const switches = () =>
    mockThreads.writes.filter((w) => w.path.endsWith(':switchDriver')).map((w) => w.body);
  const pressed = async (name: 'Chat' | 'Console') => {
    const group = await screen.findByRole('group', { name: 'View' });
    await waitFor(() => {
      expect(within(group).getByRole('button', { name })).toHaveAttribute('aria-pressed', 'true');
    });
  };
  const click = async (user: ReturnType<typeof userEvent.setup>, name: 'Chat' | 'Console') => {
    const group = await screen.findByRole('group', { name: 'View' });
    await user.click(within(group).getByRole('button', { name }));
  };
  const driverOf = (key: string) => mockThreads.threads.get(key)?.thread.driver;

  it("moves the owner's agent: the view shows Console at once, the agent follows when its turn ends", async () => {
    startRealtime();
    const user = userEvent.setup();
    await open('/threads/TH-1');
    await pressed('Chat');
    await click(user, 'Console');
    await pressed('Console');
    await waitFor(() => {
      expect(switches()).toEqual([{ to: 'console' }]);
    });
    // TH-1's turn runs: the agent moves when it ends, never cut (THR-FR-51).
    expect(driverOf('TH-1')).toBe('chat');
    expect(await screen.findByRole('tabpanel', { name: 'Terminal' })).toBeVisible();
    act(() => {
      completeMockTurn('TH-1');
    });
    await waitFor(() => {
      expect(driverOf('TH-1')).toBe('console');
    });
    await pressed('Console');
    await click(user, 'Chat');
    await pressed('Chat');
    await waitFor(() => {
      expect(switches()).toEqual([{ to: 'console' }, { to: 'chat' }]);
    });
    await waitFor(() => {
      expect(driverOf('TH-1')).toBe('chat');
    });
  });

  it('lets the last click win while the first one waits', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    await click(user, 'Console');
    await pressed('Console');
    await click(user, 'Chat');
    await pressed('Chat');
    await waitFor(() => {
      expect(switches()).toEqual([{ to: 'console' }, { to: 'chat' }]);
    });
    act(() => {
      completeMockTurn('TH-1');
    });
    expect(driverOf('TH-1')).toBe('chat');
  });

  it('keeps the last click when the first switch request is still on the way', async () => {
    const first = deferred<undefined>();
    const release = deferred<undefined>();
    server.use(
      http.post('/api/v1/threads/:key\\:switchDriver', async ({ request }) => {
        const body = (await request.clone().json()) as { to: string };
        if (body.to === 'console') {
          first.resolve(undefined);
          await release.promise;
        }
        // Pass the request on to the usual mock after the delay.
      }),
    );
    const user = userEvent.setup();
    await open('/threads/TH-1');
    await click(user, 'Console');
    await first.promise;
    try {
      await click(user, 'Chat');
      await pressed('Chat');
    } finally {
      release.resolve(undefined);
    }
    await waitFor(() => {
      expect(switches()).toHaveLength(2);
    });
    act(() => {
      completeMockTurn('TH-1');
    });
    expect(driverOf('TH-1')).toBe('chat');
    expect(switches()).toEqual([{ to: 'console' }, { to: 'chat' }]);
  });

  it('⌘⇧C does what a click does', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    await pillOf('Working');
    await user.keyboard('{Meta>}{Shift>}c{/Shift}{/Meta}');
    await pressed('Console');
    await waitFor(() => {
      expect(switches()).toEqual([{ to: 'console' }]);
    });
  });

  it("changes only a collaborator's own view", async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads/TH-1', { user: TOM_INDEX });
    await click(user, 'Console');
    await pressed('Console');
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ mode: 'console' });
    });
    expect(switches()).toEqual([]);
    expect(driverOf('TH-1')).toBe('chat');
  });

  it('opens the owner on the view where the agent is, and anyone else on the chat', async () => {
    const rec = mockThreads.threads.get('TH-1');
    if (!rec) throw new Error('fixture');
    rec.thread.driver = 'console';
    await open('/threads/TH-1');
    await pressed('Console');
    expect(await screen.findByRole('tabpanel', { name: 'Terminal' })).toBeVisible();
    cleanup();
    await open('/threads/TH-1', { user: TOM_INDEX });
    await pressed('Chat');
    expect(switches()).toEqual([]);
  });

  it('goes back to where the agent is when the switch is refused', async () => {
    server.use(
      http.post('/api/v1/threads/:key\\:switchDriver', () =>
        HttpResponse.json(
          { type: 'about:blank', title: 'The thread is not running.', status: 409 },
          { status: 409 },
        ),
      ),
    );
    const user = userEvent.setup();
    await open('/threads/TH-1');
    await click(user, 'Console');
    await pressed('Chat');
    expect(takeNotifications().map((n) => n.title)).toContain('Could not switch the driver');
  });

  it('goes back to where the agent is when the machine cannot switch, and the chat says why', async () => {
    startRealtime();
    const user = userEvent.setup();
    await open('/threads/TH-1');
    await click(user, 'Console');
    await pressed('Console');
    await waitFor(() => {
      expect(switches()).toEqual([{ to: 'console' }]);
    });
    act(() => {
      failMockSwitch('TH-1', 'console switch not available');
    });
    await pressed('Chat');
    expect(
      await screen.findByText(
        'Could not switch to console: console switch not available. Chat keeps the agent.',
      ),
    ).toBeVisible();
  });

  it('does not carry a waiting request to the next thread the owner opens', async () => {
    const user = userEvent.setup();
    const heading = async (title: string) => {
      await waitFor(() => {
        expect(screen.getByRole('heading', { level: 2 })).toHaveTextContent(title);
      });
    };
    // Tom's TH-2 runs a turn, so his click there waits for it.
    const rec = mockThreads.threads.get('TH-2');
    if (!rec) throw new Error('fixture');
    rec.turnOpen = true;
    // TH-6 is Tom's too, its agent in the chat; it is read once, so coming back needs no loading.
    await open('/threads/TH-6', { user: TOM_INDEX });
    await heading('Fix the broken links');
    await user.click(await screen.findByRole('link', { name: /Interim read/ }));
    await heading('Interim read');
    await click(user, 'Console');
    await pressed('Console');
    expect(driverOf('TH-2')).toBe('chat');
    await user.click(await screen.findByRole('link', { name: /Fix the broken links/ }));
    await heading('Fix the broken links');
    await pressed('Chat');
  });

  it('follows the agent when it ends up elsewhere', async () => {
    startRealtime();
    const user = userEvent.setup();
    await open('/threads/TH-1');
    await click(user, 'Console');
    await pressed('Console');
    // The chat let go of the agent, and then took it back.
    act(() => {
      setMockDriver('TH-1', 'none');
    });
    await pressed('Console');
    act(() => {
      setMockDriver('TH-1', 'chat');
    });
    await pressed('Chat');
  });
});

describe('the Info panel', () => {
  it('has no Context button and starts closed', async () => {
    await open('/threads/TH-1');
    await pillOf('Working');
    expect(screen.queryByRole('button', { name: 'Context' })).toBeNull();
    expect(infoPanel()).toBeNull();
  });

  it('opens from the first item of the menu and closes from its header, in the URL', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads/TH-1');
    await user.click(await menuButton());
    await user.click(await screen.findByRole('menuitem', { name: 'Info' }));
    expect(await screen.findByRole('complementary', { name: 'Thread info' })).toBeVisible();
    expect(router.state.location.search).toMatchObject({ info: 1 });
    await user.click(await menuButton());
    expect(await screen.findByRole('menuitem', { name: 'Hide info' })).toBeVisible();
    await user.keyboard('{Escape}');
    await user.click(await screen.findByRole('button', { name: 'Close info' }));
    await waitFor(() => {
      expect(infoPanel()).toBeNull();
    });
    expect(router.state.location.search).not.toHaveProperty('info');
  });

  it('closes on Back', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads/TH-1');
    await user.click(await menuButton());
    await user.click(await screen.findByRole('menuitem', { name: 'Info' }));
    await screen.findByRole('complementary', { name: 'Thread info' });
    router.history.back();
    await waitFor(() => {
      expect(infoPanel()).toBeNull();
    });
  });

  it('toggles with mod+shift+k at any width', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    await pillOf('Working');
    await user.keyboard('{Meta>}{Shift>}k{/Shift}{/Meta}');
    expect(await screen.findByRole('complementary', { name: 'Thread info' })).toBeVisible();
    await user.keyboard('{Meta>}{Shift>}k{/Shift}{/Meta}');
    await waitFor(() => {
      expect(infoPanel()).toBeNull();
    });
  });

  it('is hidden by default at 1440 px and at 1100 px', async () => {
    for (const width of [1440, 1100]) {
      window.innerWidth = width;
      await open('/threads/TH-1');
      await pillOf('Working');
      expect(infoPanel()).toBeNull();
      cleanup();
    }
  });
});

describe('the actions menu', () => {
  it('offers the owner of a running thread suspend, finish, keep awake, private, hand over and stop', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    expect(await menuItems(user)).toEqual([
      'Suspend',
      'Finish…',
      'Keep awake for 1 hour',
      'Keep awake for 2 hours',
      'Keep awake for 4 hours',
      'Keep awake for 8 hours',
      'Make private',
      'Hand over…',
      'Stop',
    ]);
  });

  it('offers resume and finish on a suspended thread', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-10');
    expect(await menuItems(user)).toEqual(['Resume', 'Finish…', 'Make private', 'Hand over…']);
  });

  it('offers suspend, finish and stop on a queued thread', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-9');
    expect(await menuItems(user)).toEqual([
      'Suspend',
      'Finish…',
      'Make private',
      'Hand over…',
      'Stop',
    ]);
  });

  it('suspends a queued thread through the menu', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-9');
    await user.click(await menuButton());
    await user.click(await screen.findByRole('menuitem', { name: 'Suspend' }));
    await waitFor(() => {
      expect(lastWrite()?.path).toBe('/api/v1/threads/TH-9:suspend');
    });
    expect(await pillOf('Suspended')).toBeVisible();
  });

  it('finishes and stops a queued thread through the menu', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-9');
    await user.click(await menuButton());
    await user.click(await screen.findByRole('menuitem', { name: 'Stop' }));
    await user.click(await screen.findByRole('button', { name: 'Stop thread' }));
    expect(await pillOf('Suspended')).toBeVisible();
    expect(lastWrite()?.path).toBe('/api/v1/threads/TH-9:stop');
  });

  it('finishes a queued thread through the menu', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-9');
    await user.click(await menuButton());
    await user.click(await screen.findByRole('menuitem', { name: 'Finish…' }));
    const dialog = await screen.findByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: 'Finish' }));
    expect(await pillOf('Done')).toBeVisible();
    expect(lastWrite()?.path).toBe('/api/v1/threads/TH-9:finish');
  });

  it('offers retry on a failed thread, and nothing on a finished one', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-7');
    expect(await menuItems(user)).toEqual(['Retry']);
  });

  it('offers Info only on a finished thread', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-3');
    await pillOf('Done');
    await user.click(await menuButton());
    expect((await screen.findAllByRole('menuitem')).map((i) => i.textContent)).toEqual(['Info']);
  });

  it('offers only Suspend or Resume to a collaborator', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1', { user: TOM_INDEX });
    await pillOf('Working');
    expect(await menuItems(user)).toEqual(['Suspend']);
  });

  it('offers a collaborator Resume on a suspended thread', async () => {
    const user = userEvent.setup();
    const rec = mockThreads.threads.get('TH-10');
    if (!rec) throw new Error('fixture');
    rec.thread.members.push({
      user_id: MOCK_USERS[INES_INDEX]?.user.id ?? '',
      role: 'collaborator',
      added_at: '2026-10-25T10:00:00.000Z',
    });
    await open('/threads/TH-10', { user: INES_INDEX });
    await pillOf('Suspended');
    expect(await menuItems(user)).toEqual(['Resume']);
  });

  it('offers a viewer Info only', async () => {
    const rec = mockThreads.threads.get('TH-1');
    if (!rec) throw new Error('fixture');
    rec.thread.members.push({
      user_id: MOCK_USERS[INES_INDEX]?.user.id ?? '',
      role: 'viewer',
      added_at: '2026-10-25T10:00:00.000Z',
    });
    await open('/threads/TH-1', { user: INES_INDEX });
    await pillOf('Working');
    const user = userEvent.setup();
    await user.click(await menuButton());
    expect((await screen.findAllByRole('menuitem')).map((i) => i.textContent)).toEqual(['Info']);
  });

  it("gives an administrator the menu of someone else's thread", async () => {
    const user = userEvent.setup();
    await open('/threads/TH-2');
    expect(await menuItems(user)).toContain('Suspend');
  });
});

describe('suspend, resume, retry and stop', () => {
  it('suspends with the version the screen shows', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    await user.click(await menuButton());
    const version = mockThreads.threads.get('TH-1')?.thread.version;
    await user.click(await screen.findByRole('menuitem', { name: 'Suspend' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        method: 'POST',
        path: '/api/v1/threads/TH-1:suspend',
        ifMatch: `"${String(version)}"`,
      });
    });
    expect(lastWrite()?.idempotencyKey).toBeTruthy();
    expect(await pillOf('Suspended')).toBeVisible();
  });

  it('resumes a suspended thread', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-10');
    await user.click(await menuButton());
    await user.click(await screen.findByRole('menuitem', { name: 'Resume' }));
    await waitFor(() => {
      expect(lastWrite()?.path).toBe('/api/v1/threads/TH-10:resume');
    });
    await waitFor(() => {
      expect(mockThreads.threads.get('TH-10')?.thread.status).not.toBe('suspended');
    });
    expect(await pillOf(/Starting|Queued/ as unknown as string)).toBeVisible();
  });

  it('retries a failed thread', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-7');
    await user.click(await menuButton());
    await user.click(await screen.findByRole('menuitem', { name: 'Retry' }));
    await waitFor(() => {
      expect(lastWrite()?.path).toBe('/api/v1/threads/TH-7:retry');
    });
    await waitFor(() => {
      expect(mockThreads.threads.get('TH-7')?.thread.status).not.toBe('failed');
    });
  });

  it('stops only after a confirmation', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    await user.click(await menuButton());
    await user.click(await screen.findByRole('menuitem', { name: 'Stop' }));
    const dialog = await screen.findByRole('dialog', { name: 'Stop this thread?' });
    expect(mockThreads.writes.filter((w) => w.path.endsWith(':stop'))).toHaveLength(0);
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(mockThreads.writes.filter((w) => w.path.endsWith(':stop'))).toHaveLength(0);
    await user.click(await menuButton());
    await user.click(await screen.findByRole('menuitem', { name: 'Stop' }));
    await user.click(
      within(await screen.findByRole('dialog')).getByRole('button', { name: 'Stop thread' }),
    );
    await waitFor(() => {
      expect(lastWrite()?.path).toBe('/api/v1/threads/TH-1:stop');
    });
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
  });
});

describe('keep awake and private', () => {
  it('keeps the machine awake for the chosen hours and can clear it', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    await user.click(await menuButton());
    await user.click(await screen.findByRole('menuitem', { name: 'Keep awake for 2 hours' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ method: 'PATCH', body: { keep_awake_hours: 2 } });
    });
    await waitFor(() => {
      expect(mockThreads.threads.get('TH-1')?.thread.keep_awake_until).toBeTruthy();
    });
    await user.click(await menuButton());
    await user.click(await screen.findByRole('menuitem', { name: 'Clear keep awake' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ method: 'PATCH', body: { keep_awake_hours: 0 } });
    });
  });

  it('makes a thread private and shares it again', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    await user.click(await menuButton());
    await user.click(await screen.findByRole('menuitem', { name: 'Make private' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ method: 'PATCH', body: { private: true } });
    });
    await user.click(await menuButton());
    await user.click(await screen.findByRole('menuitem', { name: 'Share with members' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ method: 'PATCH', body: { private: false } });
    });
  });
});

describe('Finish…', () => {
  it('finishes with a result line', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-2');
    await user.click(await menuButton());
    await user.click(await screen.findByRole('menuitem', { name: 'Finish…' }));
    const dialog = await screen.findByRole('dialog', { name: 'Finish thread' });
    await user.type(
      within(dialog).getByRole('textbox', { name: 'Result' }),
      'Answered in the thread',
    );
    await user.click(within(dialog).getByRole('button', { name: 'Finish' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        path: '/api/v1/threads/TH-2:finish',
        body: { result: 'Answered in the thread' },
      });
    });
    expect(lastWrite()?.body).not.toHaveProperty('force');
    expect(await pillOf('Done')).toBeVisible();
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('warns about uncommitted changes and retries with force', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    await user.click(await menuButton());
    await user.click(await screen.findByRole('menuitem', { name: 'Finish…' }));
    const dialog = await screen.findByRole('dialog', { name: 'Finish thread' });
    await user.click(within(dialog).getByRole('button', { name: 'Finish' }));
    expect(
      await within(dialog).findByText('This thread has uncommitted changes. Finish anyway?'),
    ).toBeVisible();
    expect(mockThreads.threads.get('TH-1')?.thread.status).toBe('running');
    await user.click(within(dialog).getByRole('button', { name: 'Finish anyway' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        path: '/api/v1/threads/TH-1:finish',
        body: { force: true },
      });
    });
    expect(await pillOf('Done')).toBeVisible();
  });
});

describe('handover', () => {
  it('asks a person to take the thread and then waits for them', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    await user.click(await menuButton());
    await user.click(await screen.findByRole('menuitem', { name: 'Hand over…' }));
    const dialog = await screen.findByRole('dialog', { name: 'Hand over this thread' });
    const submit = within(dialog).getByRole('button', { name: 'Hand over' });
    expect(submit).toBeDisabled();
    await user.click(await within(dialog).findByRole('combobox', { name: 'New owner' }));
    await user.click(await screen.findByRole('option', { name: /Ines Moreau/ }));
    await user.click(within(dialog).getByRole('button', { name: 'Hand over' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        path: '/api/v1/threads/TH-1:handover',
        body: { to: MOCK_USERS[INES_INDEX]?.user.id },
      });
    });
    const banner = await screen.findByRole('status', { name: 'Handover' });
    await waitFor(() => {
      expect(banner).toHaveTextContent('Waiting for Ines Moreau to accept');
    });
    // Pending, so no second request is offered.
    await user.click(await menuButton());
    expect((await screen.findAllByRole('menuitem')).map((i) => i.textContent)).not.toContain(
      'Hand over…',
    );
  });

  it('lets the owner withdraw a pending handover', async () => {
    const user = userEvent.setup();
    pending('TH-1', MAYA, TOM);
    await open('/threads/TH-1');
    const banner = await screen.findByRole('status', { name: 'Handover' });
    await waitFor(() => {
      expect(banner).toHaveTextContent('Waiting for Tom Becker to accept');
    });
    await user.click(within(banner).getByRole('button', { name: 'Withdraw' }));
    await waitFor(() => {
      expect(lastWrite()?.path).toBe('/api/v1/threads/TH-1:handoverDecline');
    });
    await waitFor(() => {
      expect(screen.queryByRole('status', { name: 'Handover' })).toBeNull();
    });
  });

  it('asks the new owner to accept or decline', async () => {
    const user = userEvent.setup();
    pending('TH-1', MAYA, TOM);
    await open('/threads/TH-1', { user: TOM_INDEX });
    const banner = await screen.findByRole('status', { name: 'Handover' });
    await waitFor(() => {
      expect(banner).toHaveTextContent('Maya Lind wants to hand this thread over to you');
    });
    expect(within(banner).queryByRole('button', { name: 'Withdraw' })).toBeNull();
    await user.click(within(banner).getByRole('button', { name: 'Accept' }));
    await waitFor(() => {
      expect(lastWrite()?.path).toBe('/api/v1/threads/TH-1:handoverAccept');
    });
    await waitFor(() => {
      expect(screen.queryByRole('status', { name: 'Handover' })).toBeNull();
    });
    // Tom owns it now, so the menu is his.
    expect(await menuButton()).toBeVisible();
  });

  it('declines', async () => {
    const user = userEvent.setup();
    pending('TH-1', MAYA, TOM);
    await open('/threads/TH-1', { user: TOM_INDEX });
    await user.click(
      within(await screen.findByRole('status', { name: 'Handover' })).getByRole('button', {
        name: 'Decline',
      }),
    );
    await waitFor(() => {
      expect(lastWrite()?.path).toBe('/api/v1/threads/TH-1:handoverDecline');
    });
    await waitFor(() => {
      expect(screen.queryByRole('status', { name: 'Handover' })).toBeNull();
    });
  });

  it('says who has no eligible account when accepting is refused', async () => {
    const user = userEvent.setup();
    pending('TH-1', MAYA, TOM);
    mockThreads.noEligibleSeat.add(TOM);
    await open('/threads/TH-1', { user: TOM_INDEX });
    const banner = await screen.findByRole('status', { name: 'Handover' });
    await user.click(within(banner).getByRole('button', { name: 'Accept' }));
    expect(
      await within(banner).findByText('Tom Becker has no eligible account for this agent'),
    ).toBeVisible();
    // Still pending: the choice to decline remains.
    expect(within(banner).getByRole('button', { name: 'Decline' })).toBeVisible();
  });

  it('shows the banner to nobody else', async () => {
    pending('TH-1', MAYA, TOM);
    await open('/threads/TH-1', { user: INES_INDEX });
    await pillOf('Working');
    expect(screen.queryByRole('status', { name: 'Handover' })).toBeNull();
  });
});

describe('a stale version', () => {
  it('refetches and says the thread changed (412)', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    await user.click(await menuButton());
    await pillOf('Working');
    const rec = mockThreads.threads.get('TH-1');
    if (!rec) throw new Error('fixture');
    // Someone else changed it; no realtime in this test, so the screen does not know yet.
    rec.thread.title = 'Changed by someone else';
    rec.thread.version += 1;
    takeNotifications();
    await user.click(await screen.findByRole('menuitem', { name: 'Suspend' }));
    expect(await screen.findByText('This thread changed; try again')).toBeVisible();
    expect(await screen.findByRole('heading', { name: 'Changed by someone else' })).toBeVisible();
    expect(rec.thread.status).toBe('running');
    // The retry carries the new version.
    await user.click(await menuButton());
    await user.click(await screen.findByRole('menuitem', { name: 'Suspend' }));
    await waitFor(() => {
      expect(rec.thread.status).toBe('suspended');
    });
  });
});

describe('the keyboard', () => {
  it('c opens the new-thread composer at /threads', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads/TH-1');
    await pillOf('Working');
    await user.keyboard('c');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/threads');
    });
    expect(await screen.findByRole('textbox', { name: 'Message for a new thread' })).toBeVisible();
  });

  it('does not take c typed into a field', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads/TH-1');
    await user.click(await menuButton());
    await user.click(await screen.findByRole('menuitem', { name: 'Finish…' }));
    await user.type(await screen.findByRole('textbox', { name: 'Result' }), 'c');
    expect(router.state.location.search).not.toHaveProperty('new');
  });

  it('⌘⇧C switches between chat and console', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads/TH-1');
    await pillOf('Working');
    await user.keyboard('{Meta>}{Shift>}c{/Shift}{/Meta}');
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ mode: 'console' });
    });
    await user.keyboard('{Meta>}{Shift>}c{/Shift}{/Meta}');
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ mode: 'chat' });
    });
  });
});

describe('the runner chip over the real route tree (OV4e)', () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it('shows the state of the runner the thread runs on', async () => {
    const rec = mockThreads.threads.get('TH-4');
    if (!rec?.thread.runner) throw new Error('fixture TH-4 runner');
    Object.assign(rec.thread.runner, { state: 'online', running: 2, max_running: 4 });
    const user = userEvent.setup();
    await open('/threads/TH-4');
    const head = await header();
    if (!head) throw new Error('no header');
    await user.click(await within(head).findByTitle('Runner and its limits'));
    expect(await screen.findByText('Online · 2 of 4 running')).toBeVisible();
  });

  it('says that the runner starts again, and when it is ready, while the thread is open', async () => {
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
    const online = { state: 'online', starting_until: null } as const;
    const rec = mockThreads.threads.get('TH-4');
    if (!rec?.thread.runner) throw new Error('fixture TH-4 runner');
    const { runner } = rec.thread;
    rec.thread.status = 'idle';
    Object.assign(runner, online);
    await open('/threads/TH-4');
    await header();
    const text = /is starting \(about 2 min\)\. Messages reach the agent when it is ready\./;
    expect(screen.queryByText(text)).toBeNull();

    Object.assign(runner, {
      state: 'offline',
      starting_until: new Date(Date.now() + 80_000).toISOString(),
    });
    await vi.advanceTimersByTimeAsync(15_000);
    expect(await screen.findByText(text)).toBeVisible();

    Object.assign(runner, online);
    await vi.advanceTimersByTimeAsync(15_000);
    await waitFor(() => {
      expect(screen.queryByText(text)).toBeNull();
    });
  });

  it('shows the runner a queued thread without a sandbox waits for', async () => {
    const rec = mockThreads.threads.get('TH-9');
    if (!rec) throw new Error('fixture TH-9');
    rec.thread.queue_reason = 'runner_unavailable';
    rec.thread.queue_runner = {
      name: 'edge-arm',
      running: 1,
      max_running: 2,
      last_seen: null,
      state: 'draining',
    };
    const user = userEvent.setup();
    await open('/threads/TH-9');
    const head = await header();
    if (!head) throw new Error('no header');
    const chip = await within(head).findByTitle('Runner and its limits');
    expect(chip).toHaveTextContent('edge-arm');
    await user.click(chip);
    expect(await screen.findByText('Draining')).toBeVisible();
  });
});

describe('the branch and pull request chips', () => {
  it('copies the branch and says so in a toast', async () => {
    const user = userEvent.setup();
    const copy = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue();
    await open('/threads/TH-1');
    const head = (await header()) as HTMLElement;
    await user.click(
      await within(head).findByRole('button', { name: /^Branch feat\/qc-pr-comment/ }),
    );
    expect(copy).toHaveBeenCalledWith('feat/qc-pr-comment');
    expect(await screen.findByText('Copied feat/qc-pr-comment')).toBeVisible();
    copy.mockRestore();
  });

  it('shows the branch in the toast when the clipboard fails', async () => {
    const user = userEvent.setup();
    const copy = vi.spyOn(navigator.clipboard, 'writeText').mockRejectedValue(new Error('denied'));
    await open('/threads/TH-1');
    const head = (await header()) as HTMLElement;
    await user.click(
      await within(head).findByRole('button', { name: /^Branch feat\/qc-pr-comment/ }),
    );
    // The chip shows the branch too; the toast is the second place that shows it.
    await waitFor(() => {
      expect(screen.getAllByText('feat/qc-pr-comment')).toHaveLength(2);
    });
    copy.mockRestore();
  });

  it('shows the first branch and +N with all of them in the tooltip', async () => {
    const rec = mockThreads.threads.get('TH-1');
    if (!rec) throw new Error('fixture');
    rec.thread.repos.push({
      repo: 'acme-docs',
      branch: 'docs/qc',
      base_branch: 'main',
      created_branch: true,
    });
    await open('/threads/TH-1');
    const head = (await header()) as HTMLElement;
    const chip = await within(head).findByRole('button', { name: /^Branch feat\/qc-pr-comment/ });
    expect(chip).toHaveTextContent('+1');
    expect(chip).toHaveAttribute('title', expect.stringContaining('docs/qc'));
  });

  it('shows the pull request with its state in the name and opens it on GitHub', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    const head = (await header()) as HTMLElement;
    // #412 has 2 of 9 failed check suites in the fixtures (TC9b).
    const chip = await within(head).findByRole('button', {
      name: 'Pull request #412: Checks failed',
    });
    expect(chip).toHaveTextContent('#412');
    await user.click(chip);
    const dialog = await screen.findByRole('dialog', { name: 'Pull request #412' });
    expect(within(dialog).getByText('Checks failed')).toBeVisible();
    expect(within(dialog).getByText('2 of 9 checks failed')).toBeVisible();
    expect(within(dialog).getByRole('link', { name: 'Open on GitHub' })).toHaveAttribute(
      'href',
      expect.stringContaining('/pull/412'),
    );
  });

  it('shows the most relevant pull request and lists every one in the popover', async () => {
    const user = userEvent.setup();
    const rec = mockThreads.threads.get('TH-1');
    if (!rec) throw new Error('fixture');
    rec.thread.pull_requests.push({
      id: '0192f3a0-0000-7000-8000-00000000d3ff',
      repo: 'acme-app',
      number: 430,
      url: 'https://github.example/acme/acme-app/pull/430',
      head_branch: 'feat/qc-pr-comment',
      state: 'merged',
      draft: false,
      status: 'merged',
      checks: { total: 0, failed: 0, pending: 0 },
    });
    await open('/threads/TH-1');
    const head = (await header()) as HTMLElement;
    // An open pull request (a failing one is open) comes before a newer merged one.
    const chip = await within(head).findByRole('button', {
      name: 'Pull request #412: Checks failed',
    });
    expect(within(head).queryByRole('button', { name: /#430/ })).toBeNull();
    await user.click(chip);
    const dialog = await screen.findByRole('dialog', { name: 'Pull requests' });
    expect(
      within(dialog)
        .getAllByRole('region')
        .map((entry) => entry.getAttribute('aria-label')),
    ).toEqual(['Pull request #412', 'Pull request #430']);
    expect(within(dialog).getByText('Merged')).toBeVisible();
  });
});

describe('the changes chip (TC8)', () => {
  const report = (files: [string, number, number][]) => {
    const rec = mockThreads.threads.get('TH-1');
    if (!rec) throw new Error('fixture');
    rec.thread.git = {
      repos: [
        {
          repo: 'acme-app',
          branch: 'feat/qc-pr-comment',
          ahead: 2,
          files_changed: files.length,
          additions: files.reduce((sum, [, a]) => sum + a, 0),
          deletions: files.reduce((sum, [, , d]) => sum + d, 0),
          files: files.map(([path, additions, deletions]) => ({
            path,
            additions,
            deletions,
            status: 'modified' as const,
          })),
          more: 0,
        },
      ],
      reported_at: '2026-12-04T10:05:00.000Z',
    };
    rec.thread.version += 1;
  };

  it('shows the files and lines after the pull request chip, and lists them in the popover', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    const head = (await header()) as HTMLElement;
    const chip = await within(head).findByTitle('Uncommitted changes');
    expect(chip).toHaveTextContent('2 files+103−9');
    const pr = within(head).getByRole('button', { name: 'Pull request #412: Checks failed' });
    expect(pr.compareDocumentPosition(chip) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    await user.click(chip);
    const popup = await screen.findByRole('dialog', { name: 'Uncommitted changes' });
    expect(within(popup).getByText('internal/gate/comment.go')).toBeInTheDocument();
    expect(within(popup).getByText('internal/gate/comment_test.go')).toBeInTheDocument();
    expect(popup).toHaveTextContent('Ask it in chat to commit now.');
  });

  it('refetches the thread when the popover opens, so the list is current', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    const head = (await header()) as HTMLElement;
    const chip = await within(head).findByTitle('Uncommitted changes');
    report([
      ['internal/gate/comment.go', 62, 9],
      ['internal/gate/comment_test.go', 41, 0],
      ['internal/gate/render.go', 5, 2],
    ]);
    await user.click(chip);
    const popup = await screen.findByRole('dialog', { name: 'Uncommitted changes' });
    expect(await within(popup).findByText('internal/gate/render.go')).toBeInTheDocument();
    expect(chip).toHaveTextContent('3 files+108−11');
  });

  it('follows a live update and hides when the tree is clean', async () => {
    startRealtime();
    await open('/threads/TH-1');
    const head = (await header()) as HTMLElement;
    await within(head).findByTitle('Uncommitted changes');
    report([]);
    act(() => {
      commitChange(['entity:TH-1', 'collection:threads'], {
        ref: 'TH-1',
        event_type: 'threads.thread.updated',
        op: 'updated',
      });
    });
    await waitFor(() => {
      expect(within(head).queryByTitle('Uncommitted changes')).toBeNull();
    });
  });

  it('is not shown for a thread with no report', async () => {
    await open('/threads/TH-2');
    const head = (await header()) as HTMLElement;
    await within(head).findByRole('heading', { level: 2 });
    expect(within(head).queryByTitle('Uncommitted changes')).toBeNull();
  });
});

describe('Connect', () => {
  const connect = () => screen.queryByRole('button', { name: 'Connect' });
  /** The owner sees Console where the agent is there (OS5c-3 D1). */
  const agentInConsole = (key: string) => {
    const rec = mockThreads.threads.get(key);
    if (rec) rec.thread.driver = 'console';
  };

  it('copies the command for the owner on a running thread in console mode', async () => {
    const user = userEvent.setup();
    const copy = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue();
    agentInConsole('TH-1');
    await open('/threads/TH-1?mode=console');
    await user.click(await screen.findByRole('button', { name: 'Connect' }));
    expect(copy).toHaveBeenCalledWith('wrapt thread ssh TH-1');
    expect(
      await screen.findByText('Connect command copied. Paste it in your terminal.'),
    ).toBeVisible();
    copy.mockRestore();
  });

  it('shows it on an idle thread to its owner', async () => {
    agentInConsole('TH-2');
    await open('/threads/TH-2?mode=console', { user: TOM_INDEX });
    expect(await screen.findByRole('button', { name: 'Connect' })).toBeVisible();
  });

  it('shows the command in the toast when the clipboard fails', async () => {
    const user = userEvent.setup();
    const copy = vi.spyOn(navigator.clipboard, 'writeText').mockRejectedValue(new Error('denied'));
    agentInConsole('TH-1');
    await open('/threads/TH-1?mode=console');
    await user.click(await screen.findByRole('button', { name: 'Connect' }));
    expect(await screen.findByText('Copy this command: wrapt thread ssh TH-1')).toBeVisible();
    copy.mockRestore();
  });

  it('is not in chat mode', async () => {
    await open('/threads/TH-1');
    await header();
    expect(connect()).toBeNull();
  });

  it('is not shown to a collaborator or to an administrator who is not the owner', async () => {
    await open('/threads/TH-1?mode=console', { user: TOM_INDEX });
    await header();
    expect(connect()).toBeNull();
    cleanup();
    await open('/threads/TH-2?mode=console', { user: 0 });
    await header();
    expect(connect()).toBeNull();
  });

  it.each([
    ['TH-9', 'Queued'],
    ['TH-10', 'Suspended'],
    ['TH-3', 'Done'],
  ])('is not shown on %s (%s)', async (key) => {
    await open(`/threads/${key}?mode=console`, { user: TOM_INDEX });
    await header();
    expect(connect()).toBeNull();
  });

  it('is not shown, and the Console tab is hidden, when the runner has no console', async () => {
    const rec = mockThreads.threads.get('TH-6');
    if (!rec?.thread.runner) throw new Error('fixture');
    rec.thread.runner.console = 'none';
    await open('/threads/TH-6', { user: TOM_INDEX });
    await header();
    const group = await screen.findByRole('group', { name: 'View' }).catch(() => null);
    expect(group).toBeNull();
    expect(screen.queryByRole('button', { name: 'Console' })).toBeNull();
    expect(connect()).toBeNull();
  });

  it('shows the chat for ?mode=console when the runner has no console', async () => {
    const rec = mockThreads.threads.get('TH-6');
    if (!rec?.thread.runner) throw new Error('fixture');
    rec.thread.runner.console = 'none';
    await open('/threads/TH-6?mode=console', { user: TOM_INDEX });
    expect(await screen.findByRole('region', { name: 'Conversation' })).toHaveAttribute(
      'data-mode',
      'chat',
    );
    expect(screen.queryByRole('tabpanel', { name: 'Terminal' })).toBeNull();
  });
});
