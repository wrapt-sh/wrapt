import { cleanup, screen, waitFor, fireEvent, within } from '@testing-library/react';
import { http, HttpResponse } from 'msw';
import { ws } from 'msw/ws';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import userEvent from '@testing-library/user-event';
import { consoleGatewayHandler } from '@/mocks/console-gateway';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockThreads } from '@/mocks/threads';
import { open, server, setupThreadsWorld } from './harness';

/* The Console view (AG6b F1, D8): the console package, its tab bar (OS5c-3) and presence. */
setupThreadsWorld();

/* The gateway is not part of the world: a socket that accepts and stays silent keeps the test off the
   network. jsdom has no font loading, which the console awaits to refit its cells. */
const gateway = ws.link('wss://console.wrapt.example/console');
afterEach(() => {
  // A test's own gateway answers only its own sockets.
  server.resetHandlers();
});
beforeEach(() => {
  server.use(gateway.addEventListener('connection', () => undefined));
  Object.defineProperty(document, 'fonts', {
    configurable: true,
    value: { ready: Promise.resolve() },
  });
});

const TOM_INDEX = 1;
const INES_INDEX = 3;
/** The owner opens on the view where the agent is (OS5c-3 D1): these tests want the console. */
const setDriver = (key: string, driver: 'chat' | 'console') => {
  const rec = mockThreads.threads.get(key);
  if (!rec) throw new Error('fixture');
  rec.thread.driver = driver;
};
beforeEach(() => {
  setDriver('TH-1', 'console');
});
const asViewer = (key: string) => {
  mockThreads.threads.get(key)?.thread.members.push({
    user_id: MOCK_USERS[INES_INDEX]?.user.id ?? '',
    role: 'viewer',
    added_at: '2026-10-25T10:00:00.000Z',
  });
};

describe('the real console', () => {
  it('mounts the console package: its terminal group is there and there is no connect bar', async () => {
    await open('/threads/TH-1?mode=console');
    expect(await screen.findByRole('tabpanel', { name: 'Terminal' })).toBeVisible();
    expect(screen.queryByText('wrapt thread ssh TH-1')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Copy' })).toBeNull();
  });

  it('says that the runner is starting while the terminal has no connection', async () => {
    server.use(
      http.post(
        '/api/v1/threads/:key/console/ticket',
        () => new HttpResponse(null, { status: 503 }),
      ),
    );
    const thread = mockThreads.threads.get('TH-4')?.thread;
    if (!thread?.runner) throw new Error('fixture TH-4 runner');
    thread.status = 'idle';
    setDriver('TH-4', 'console');
    Object.assign(thread.runner, {
      state: 'offline',
      starting_until: new Date(Date.now() + 80_000).toISOString(),
    });
    await open('/threads/TH-4?mode=console');
    expect(
      await screen.findByText('No connection to the terminal while the runner is starting.'),
    ).toBeVisible();
  });

  it('points to Resume in the menu while the thread is suspended, if the person has it', async () => {
    const words = 'The thread is not running (suspended).';
    server.use(
      http.post('/api/v1/threads/:key/console/ticket', () =>
        HttpResponse.json(
          { code: 'thread_not_running', status: 409, title: words, detail: words },
          { status: 409, headers: { 'content-type': 'application/problem+json' } },
        ),
      ),
    );
    const thread = mockThreads.threads.get('TH-1')?.thread;
    if (!thread) throw new Error('fixture');
    thread.status = 'suspended';
    await open('/threads/TH-1?mode=console');
    const hint = `${words} Choose Resume in the thread’s menu to go on.`;
    expect(await screen.findByText(hint)).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Thread actions' }));
    expect(await screen.findByRole('menuitem', { name: 'Resume' })).toBeVisible();
    cleanup();

    asViewer('TH-1');
    await open('/threads/TH-1?mode=console', { user: INES_INDEX });
    expect(await screen.findByText(words)).toBeVisible();
  });

  it('lets the terminal fill the pane and refits it when the pane is resized', async () => {
    const observers: { callback: () => void; targets: Element[] }[] = [];
    vi.stubGlobal(
      'ResizeObserver',
      class {
        readonly entry: { callback: () => void; targets: Element[] };
        constructor(callback: () => void) {
          this.entry = { callback, targets: [] };
          observers.push(this.entry);
        }
        observe(target: Element) {
          this.entry.targets.push(target);
        }
        unobserve() {}
        disconnect() {}
      },
    );
    await open('/threads/TH-1?mode=console');
    const term = await screen.findByRole('tabpanel', { name: 'Terminal' });
    // The pane chain is a flex column that hands the terminal the rest of the height.
    expect(term.parentElement?.parentElement?.className).toContain('wrapt-console');
    await waitFor(() => {
      expect(observers.some((o) => o.targets.includes(term))).toBe(true);
    });
    const observed = observers.find((o) => o.targets.includes(term));
    expect(() => {
      observed?.callback();
    }).not.toThrow();
    vi.unstubAllGlobals();
  });

  it('asks for a console ticket for this thread and leaves out the fallback panel', async () => {
    await open('/threads/TH-1?mode=console');
    await screen.findByRole('tabpanel', { name: 'Terminal' });
    await waitFor(() => {
      expect(mockThreads.tickets.map((t) => t.key)).toEqual(['TH-1']);
    });
    expect(screen.queryByText(/browser console is not available/)).toBeNull();
    expect(screen.queryByRole('textbox', { name: 'Terminal' })).toBeNull();
    expect(screen.queryByText(/Chat and console are the same agent session/)).toBeNull();
  });

  it('gives the owner an interactive ticket and a viewer a read-only one', async () => {
    await open('/threads/TH-1?mode=console');
    await screen.findByRole('tabpanel', { name: 'Terminal' });
    await waitFor(() => {
      expect(mockThreads.tickets).toHaveLength(1);
    });
    expect(mockThreads.tickets[0]?.mode).toBe('interactive');
    expect(screen.queryByText('Read-only')).toBeNull();
  });

  it('shows a viewer the read-only mark', async () => {
    asViewer('TH-1');
    await open('/threads/TH-1?mode=console', { user: INES_INDEX });
    expect(await screen.findByText('Read-only')).toBeVisible();
    expect(mockThreads.tickets[0]?.mode).toBe('read-only');
  });
});

/*
 * OS5c-3 D1 and D3: the header's switch is
 * the handoff, so the console has no driver row; its tab bar names the agent and who watches.
 */
describe('the tab bar', () => {
  const noDriverRow = () => {
    expect(screen.queryByRole('status', { name: 'Driver' })).toBeNull();
    expect(screen.queryByText(/has the agent/)).toBeNull();
    for (const name of ['Continue in console', 'Interrupt and continue', 'Back to chat'])
      expect(screen.queryByRole('button', { name })).toBeNull();
    expect(screen.queryByText(/Driver:/)).toBeNull();
  };

  it("shows the owner one tab, the agent's, and no driver row", async () => {
    await open('/threads/TH-1?mode=console');
    const tabs = await screen.findByRole('tablist', { name: 'Console tabs' });
    const agent = within(tabs).getByRole('tab', { name: 'Claude Code' });
    expect(agent).toHaveAttribute('aria-selected', 'true');
    expect(within(agent).getByRole('img', { hidden: true, name: 'Claude Code' })).toHaveAttribute(
      'data-agent',
      'claude',
    );
    expect(within(tabs).getAllByRole('tab')).toHaveLength(1);
    noDriverRow();
  });

  it('shows a collaborator and a viewer no driver row either', async () => {
    setDriver('TH-1', 'chat');
    await open('/threads/TH-1?mode=console', { user: TOM_INDEX });
    await screen.findByRole('tablist', { name: 'Console tabs' });
    noDriverRow();
    cleanup();
    asViewer('TH-1');
    await open('/threads/TH-1?mode=console', { user: INES_INDEX });
    await screen.findByRole('tablist', { name: 'Console tabs' });
    noDriverRow();
  });

  it('shows each person watching once, by name, with whether they can type', async () => {
    server.use(
      gateway.addEventListener('connection', ({ client }) => {
        client.send(
          JSON.stringify({
            t: 'status',
            driver: 'console',
            windows: ['agent', 'shell'],
            tabs: true,
            viewers: [
              { user: '@maya', mode: 'interactive' },
              { user: '@tom', mode: 'read-only' },
              { user: '@maya', mode: 'read-only' },
            ],
            sizedBy: '@maya',
          }),
        );
      }),
    );
    await open('/threads/TH-1?mode=console');
    const who = await screen.findByRole('group', { name: 'Watching' });
    expect(
      await within(who).findByRole('img', {
        name: 'You: can type; the terminal has their window size',
      }),
    ).toBeVisible();
    expect(await within(who).findByRole('img', { name: 'Tom Becker: read-only' })).toBeVisible();
    expect(within(who).getAllByRole('img')).toHaveLength(2);
    expect(screen.getByRole('tab', { name: 'Shell' })).toBeVisible();
    expect(screen.getByRole('button', { name: 'New shell tab' })).toBeVisible();
    expect(screen.queryByText(/@maya|@tom/)).toBeNull();
  });

  it('lets the owner open a shell tab and close one, on the mock gateway', async () => {
    server.use(consoleGatewayHandler('tabs'));
    const user = userEvent.setup();
    await open('/threads/TH-1?mode=console');
    expect(await screen.findByRole('tab', { name: 'Setup failed' })).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'New shell tab' }));
    await waitFor(() => {
      expect(screen.getByRole('tab', { name: 'Shell 3' })).toHaveAttribute('aria-selected', 'true');
    });
    screen.getByRole('tab', { name: 'Shell 2' }).focus();
    await user.keyboard('{Delete}');
    await waitFor(() => {
      expect(screen.queryByRole('tab', { name: 'Shell 2' })).toBeNull();
    });
    expect(screen.getAllByRole('tab').map((tab) => tab.getAttribute('title'))).toEqual([
      'Claude Code',
      'Shell',
      'Setup failed',
      'Shell 3',
    ]);
  });

  it('shows a collaborator the same tabs, read-only, without + or x', async () => {
    server.use(consoleGatewayHandler('tabs'));
    setDriver('TH-1', 'chat');
    await open('/threads/TH-1?mode=console', { user: TOM_INDEX });
    expect(await screen.findByRole('tab', { name: 'Shell 2' })).toBeVisible();
    expect(await screen.findByText('Read-only')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'New shell tab' })).toBeNull();
    expect(screen.queryByLabelText('Close Shell 2')).toBeNull();
  });
});

describe('presence', () => {
  it('posts presence from the terminal at most once a minute', async () => {
    await open('/threads/TH-1?mode=console');
    const term = await screen.findByRole('tabpanel', { name: 'Terminal' });
    fireEvent.wheel(term);
    fireEvent.keyDown(term, { key: 'a' });
    fireEvent.pointerDown(term);
    await waitFor(() => {
      expect(mockThreads.presence).toHaveLength(1);
    });
    expect(mockThreads.presence[0]?.key).toBe('TH-1');
  });
});
