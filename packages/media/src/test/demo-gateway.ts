import { createDefaultNetworkOptions } from 'msw/browser';
import { defineNetwork, InterceptorSource } from 'msw/experimental';
import { ws, type WebSocketData, type WebSocketHandlerConnection } from 'msw/ws';
import { ConsoleTicketError } from '../console/ConsoleConnection';
import type { ClientFrame, ConsoleTicket, GatewayFrame, GetTicket } from '../console/frames';

export type DemoScenario =
  'mockup' | 'interactive' | 'read-only' | 'reconnecting' | 'lost' | 'catching-up';

/**
 * The tabs of the mockup's bar (`cnBar`): the agent's, two shells and a setup that failed. The
 * gateway sends one viewer a connection, so `@mo`, who has two browser tabs, comes twice.
 */
export const DEMO_STATUS = {
  t: 'status',
  driver: 'console',
  windows: ['agent', 'shell', 'shell-2', 'setup'],
  tabs: true,
  setup: 'failed',
  viewers: [
    { user: '@mo', mode: 'interactive' },
    { user: '@mo', mode: 'read-only' },
    { user: '@maya', mode: 'read-only' },
  ],
  sizedBy: '@mo',
} satisfies GatewayFrame;
/** Fictional TH-1 output. */
export const MOCKUP_OUTPUT = [
  '\u001b[90mmo@vm-7f2c:~/repos/acme-shop (feat/qc-pr-comment)$ \u001b[0m\n',
  '\u001b[33m✻ Claude Code\u001b[90m  · claude-pool-02 · wrapt-2026.10.18\u001b[0m\n\n',
  '> Cap at 15 rows and sort by risk: tests whose sources are in the changed files first.\n\n',
  '\u001b[32m● \u001b[0mUpdate(internal/gate/comment.go)\n',
  '\u001b[90m  ⎿  Updated internal/gate/comment.go with 14 additions and 3 removals\u001b[0m\n',
  '\u001b[32m● \u001b[0mBash(go test ./internal/gate/... -run TestRenderGateComment)\n',
  '\u001b[33m  ⎿  Running…\u001b[0m\n\n',
  '\u001b[90m  esc to interrupt · ctx: T-205, M-40, N-9\u001b[0m\n',
]
  .join('')
  .replaceAll('\n', '\r\n');

/** Browser-only MSW gateway. It intercepts sockets without a service worker or external traffic. */
export function createDemoGateway(scenario: DemoScenario) {
  const url = 'wss://console.wrapt.example/console';
  const link = ws.link(url);
  const connections: WebSocketHandlerConnection[] = [];
  const received: WebSocketData[] = [];
  const timers = new Set<ReturnType<typeof setTimeout>>();
  const handler = link.addEventListener('connection', (connection) => {
    connections.push(connection);
    let windows = [...DEMO_STATUS.windows];
    let shown = 'agent';
    const send = (frame: GatewayFrame) => {
      connection.client.send(JSON.stringify(frame));
    };
    connection.client.addEventListener('message', (event) => {
      received.push(event.data);
      // The machine's side of the tabs, enough for the stories: select, open and close.
      if (typeof event.data !== 'string') return;
      const frame = JSON.parse(event.data) as ClientFrame;
      if (frame.t === 'window') {
        shown = frame.name;
        send({ t: 'selected', window: frame.name });
      }
      if (frame.t === 'window_open') {
        let n = 1;
        while (windows.includes(n === 1 ? 'shell' : `shell-${String(n)}`)) n += 1;
        const name = n === 1 ? 'shell' : `shell-${String(n)}`;
        windows = [...windows, name];
        send({ ...DEMO_STATUS, windows });
        shown = name;
        send({ t: 'selected', window: name });
      }
      if (frame.t === 'window_close') {
        windows = windows.filter((name) => name !== frame.name);
        send({ ...DEMO_STATUS, windows });
        // As threadd: the viewer of a closed tab goes to the agent's.
        if (shown === frame.name) {
          shown = 'agent';
          send({ t: 'selected', window: 'agent' });
        }
      }
    });
    const timer = setTimeout(() => {
      timers.delete(timer);
      connection.client.send(new TextEncoder().encode(MOCKUP_OUTPUT));
      if (scenario === 'interactive' || scenario === 'read-only') send(DEMO_STATUS);
      if (scenario === 'reconnecting' || scenario === 'lost') {
        connection.client.send(
          JSON.stringify({
            t: 'error',
            code: scenario === 'lost' ? 'forbidden' : 'unavailable',
          } satisfies GatewayFrame),
        );
      }
      if (scenario === 'catching-up') connection.client.send('{"t":"catching_up"}');
    }, 10);
    timers.add(timer);
  });
  const network = defineNetwork({
    // Keep only MSW's WebSocket source. These fixtures make no HTTP requests.
    sources: createDefaultNetworkOptions().sources.filter(
      (source) => source instanceof InterceptorSource,
    ),
    handlers: [handler],
    onUnhandledFrame: 'bypass',
    context: { quiet: true },
  });
  let started = false;
  let attempts = 0;
  const getTicket: GetTicket = () => {
    if (!started) {
      network.enable();
      started = true;
    }
    attempts += 1;
    if (scenario === 'reconnecting' && attempts > 1)
      return Promise.reject(new ConsoleTicketError(503));
    return Promise.resolve({
      url,
      ticket: `demo-${String(attempts)}`,
      expires_in: 60,
      mode: scenario === 'read-only' ? 'read-only' : 'interactive',
    } satisfies ConsoleTicket);
  };
  return {
    getTicket,
    received,
    connections,
    send(frame: GatewayFrame | Uint8Array) {
      connections.at(-1)?.client.send('t' in frame ? JSON.stringify(frame) : new Uint8Array(frame));
    },
    dispose() {
      timers.forEach((timer) => {
        clearTimeout(timer);
      });
      connections.forEach(({ client }) => {
        client.close();
      });
      network.disable();
    },
  };
}
