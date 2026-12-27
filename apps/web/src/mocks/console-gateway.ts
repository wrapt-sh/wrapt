import { ws, type WebSocketHandler } from 'msw';
import type { ClientFrame, GatewayFrame } from '@wrapt/media/console';
import { mockThreads } from './threads';

/*
 * A console gateway for the mock build (OS5c-3): the visual specs and `dev:mock` turn it on with
 * `wrapt.mock.console` in localStorage; without it the console's socket finds no server and the
 * console shows its "connection lost" bar, as before. It speaks the browser protocol (ADR-0053):
 * the screen as bytes, a `status` with the machine's tabs, and `selected` for the tab a person
 * picked; a person who is not the thread's owner is downgraded to read-only, as the real gateway
 * does (THR-FR-41). Fictional output only.
 */

export type MockConsoleScenario = 'one-tab' | 'tabs';

const GATEWAY = 'wss://console.wrapt.example/console';

const lines = (...rows: string[]) => rows.join('\r\n') + '\r\n';

/** What each window shows: the agent at work, a shell and a setup that failed. */
const SCREENS: Readonly<Record<string, string>> = {
  agent: lines(
    '\u001b[33m✻ Claude Code\u001b[90m  · claude-pool-02 · wrapt-2026.10.18\u001b[0m',
    '',
    '> Cap at 15 rows and sort by risk: tests whose sources are in the changed files first.',
    '',
    '\u001b[32m● \u001b[0mUpdate(internal/gate/comment.go)',
    '\u001b[90m  ⎿  Updated internal/gate/comment.go with 14 additions and 3 removals\u001b[0m',
    '\u001b[32m● \u001b[0mBash(go test ./internal/gate/... -run TestRenderGateComment)',
    '\u001b[33m  ⎿  Running…\u001b[0m',
  ),
  shell: lines(
    '\u001b[90mmaya@vm-7f2c:~/workspace$ \u001b[0mgit status --short',
    '\u001b[33m M internal/gate/comment.go\u001b[0m',
    '\u001b[90mmaya@vm-7f2c:~/workspace$ \u001b[0m',
  ),
  setup: lines(
    '\u001b[90m$ npm ci\u001b[0m',
    'added 812 packages in 21s',
    '\u001b[90m$ npm run db:migrate\u001b[0m',
    '\u001b[31mError: connect ECONNREFUSED 127.0.0.1:5432\u001b[0m',
    '\u001b[90mSetup failed (exit 1) 14:02. The agent started anyway.\u001b[0m',
  ),
};

/** The window's screen as bytes; copied into this realm's `Uint8Array`, which MSW checks for. */
const screenOf = (name: string) =>
  Uint8Array.from(
    new TextEncoder().encode(
      '\u001b[2J\u001b[H' +
        (SCREENS[name] ?? SCREENS[name.startsWith('shell') ? 'shell' : 'agent'] ?? ''),
    ),
  );

/** The machine's tabs and who watches, as the gateway reports them. */
function statusOf(scenario: MockConsoleScenario, windows: readonly string[]): GatewayFrame {
  return {
    t: 'status',
    driver: 'console',
    windows: [...windows],
    tabs: true,
    ...(windows.includes('setup') ? { setup: 'failed' as const } : {}),
    // One entry a connection: Maya has the thread open in two browser tabs.
    viewers:
      scenario === 'one-tab'
        ? [{ user: '@maya', mode: 'interactive' }]
        : [
            { user: '@maya', mode: 'interactive' },
            { user: '@tom', mode: 'read-only' },
            { user: '@maya', mode: 'read-only' },
          ],
    sizedBy: '@maya',
  };
}

/** Whether the ticket in the socket's address is the thread owner's. */
function ownerOf(url: URL): boolean {
  const n = Number(url.searchParams.get('ticket')?.replace('mock-ticket-', ''));
  const ticket = mockThreads.tickets[n - 1];
  if (!ticket) return false;
  return mockThreads.threads.get(ticket.key)?.thread.owner_id === ticket.userId;
}

export function consoleGatewayHandler(scenario: MockConsoleScenario): WebSocketHandler {
  return ws.link(GATEWAY).addEventListener('connection', ({ client }) => {
    let windows: string[] =
      scenario === 'one-tab' ? ['agent'] : ['agent', 'shell', 'shell-2', 'setup'];
    let selected = 'agent';
    const owner = ownerOf(client.url);
    const send = (frame: GatewayFrame) => {
      client.send(JSON.stringify(frame));
    };
    const show = (name: string) => {
      selected = name;
      send({ t: 'selected', window: name });
      client.send(screenOf(name));
    };
    client.addEventListener('message', (event) => {
      if (typeof event.data !== 'string') return;
      let frame: ClientFrame;
      try {
        frame = JSON.parse(event.data) as ClientFrame;
      } catch {
        return;
      }
      if (frame.t === 'window' && windows.includes(frame.name)) show(frame.name);
      // Only the owner opens and closes tabs; at most 8 shells.
      if (!owner) return;
      if (frame.t === 'window_open' && windows.filter((w) => w.startsWith('shell')).length < 8) {
        let n = 1;
        while (windows.includes(n === 1 ? 'shell' : `shell-${String(n)}`)) n += 1;
        const name = n === 1 ? 'shell' : `shell-${String(n)}`;
        windows = [...windows, name];
        send(statusOf(scenario, windows));
        show(name);
      }
      if (frame.t === 'window_close' && frame.name !== 'agent' && windows.includes(frame.name)) {
        windows = windows.filter((w) => w !== frame.name);
        send(statusOf(scenario, windows));
        // As threadd: the viewer of a closed tab goes to the agent's.
        if (selected === frame.name) show('agent');
      }
    });
    if (!owner) send({ t: 'mode', readOnly: true });
    send(statusOf(scenario, windows));
    client.send(screenOf(selected));
  });
}

/** The scenario `wrapt.mock.console` asks for, if any. */
export function mockConsoleScenario(): MockConsoleScenario | null {
  try {
    const value = localStorage.getItem('wrapt.mock.console');
    return value === 'one-tab' || value === 'tabs' ? value : null;
  } catch {
    return null;
  }
}
