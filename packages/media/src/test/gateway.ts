import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { ws, type WebSocketHandlerConnection, type WebSocketData } from 'msw/ws';
import type { ConsoleTicket, GatewayFrame } from '../console/frames';

export const APP_ORIGIN = 'http://localhost:3000';
export const GATEWAY_URL = 'wss://console.wrapt.example/console';

/** MSW's real WebSocket interception; only the terminal renderer is stubbed in DOM tests. */
export function fakeGateway() {
  const link = ws.link(GATEWAY_URL);
  const connections: WebSocketHandlerConnection[] = [];
  const received: WebSocketData[] = [];
  const tickets: string[] = [];
  let mode: ConsoleTicket['mode'] = 'interactive';
  let ticketStatus = 200;
  let ticketReason: string | undefined;
  const server = setupServer(
    http.get(`${APP_ORIGIN}/api/v1/bootstrap`, () =>
      HttpResponse.json({ csrf_token: 'test-csrf' }),
    ),
    http.post(`${APP_ORIGIN}/api/v1/threads/:key/console/ticket`, async ({ request, params }) => {
      if (ticketStatus !== 200)
        return ticketReason === undefined
          ? new HttpResponse(null, { status: ticketStatus, headers: { 'Content-Length': '0' } })
          : HttpResponse.json(
              { code: 'refused', status: ticketStatus, detail: ticketReason },
              { status: ticketStatus, headers: { 'content-type': 'application/problem+json' } },
            );
      const body: unknown = await request.json();
      if (
        params['key'] !== 'TH-1' ||
        request.headers.get('X-CSRF-Token') !== 'test-csrf' ||
        JSON.stringify(body) !== JSON.stringify({ kind: 'console' })
      ) {
        return new HttpResponse(null, { status: 400 });
      }
      const ticket = `single-use-${String(tickets.length + 1)}`;
      tickets.push(ticket);
      return HttpResponse.json({
        url: GATEWAY_URL,
        ticket,
        expires_in: 60,
        mode,
      } satisfies ConsoleTicket);
    }),
    link.addEventListener('connection', (connection) => {
      connections.push(connection);
      connection.client.addEventListener('message', (event) => received.push(event.data));
    }),
  );
  return {
    server,
    connections,
    received,
    tickets,
    reset() {
      connections.forEach(({ client }) => {
        client.close();
      });
      connections.length = 0;
      received.length = 0;
      tickets.length = 0;
      mode = 'interactive';
      ticketStatus = 200;
      ticketReason = undefined;
    },
    setMode(value: ConsoleTicket['mode']) {
      mode = value;
    },
    /** The next ticket requests get this status, with `reason` as the problem's detail. */
    setTicketStatus(value: number, reason?: string) {
      ticketStatus = value;
      ticketReason = reason;
    },
    send(frame: GatewayFrame | Uint8Array, index = connections.length - 1) {
      const client = connections[index]?.client;
      if (!client) throw new Error('No fake console viewer connected');
      client.send('t' in frame ? JSON.stringify(frame) : new Uint8Array(frame));
    },
    close(index = connections.length - 1) {
      connections[index]?.client.close();
    },
  };
}
