import { describe, expect, it } from 'vitest';
import { changeFrame, createMockRealtimeServer } from './index.ts';

const hello = JSON.stringify({ t: 'hello', client: 'web/test', subs: [] });

describe('createMockRealtimeServer', () => {
  it('opens, answers hello with welcome and ping with pong, and records frames', async () => {
    const server = createMockRealtimeServer();
    const ws = new server.WebSocket('ws://localhost/api/v1/ws');
    const received: string[] = [];
    ws.onmessage = (e) => {
      received.push(String(e.data));
    };
    expect(ws.readyState).toBe(0);
    await server.flush();
    expect(ws.readyState).toBe(1);
    ws.send(hello);
    ws.send(JSON.stringify({ t: 'ping' }));
    await server.flush();
    expect(received.map((r) => (JSON.parse(r) as { t: string }).t)).toEqual(['welcome', 'pong']);
    expect(server.framesOf('hello')).toHaveLength(1);
    expect(server.connections).toHaveLength(1);
  });

  it('emits frames, closes with a code and refuses connections', async () => {
    const server = createMockRealtimeServer();
    const ws = new server.WebSocket('ws://x/');
    const got: unknown[] = [];
    let closed: number | undefined;
    ws.onmessage = (e) => got.push(JSON.parse(String(e.data)));
    ws.onclose = (e) => {
      closed = e.code;
    };
    await server.flush();
    server.emit(changeFrame({ ref: 'T-1', version: 2 }));
    expect(got).toHaveLength(1);
    server.close(4401);
    expect(closed).toBe(4401);
    expect(ws.readyState).toBe(3);

    server.refuse();
    const ws2 = new server.WebSocket('ws://x/');
    let errored = false;
    let code2: number | undefined;
    ws2.onerror = () => {
      errored = true;
    };
    ws2.onclose = (e) => {
      code2 = e.code;
    };
    await server.flush();
    expect(errored).toBe(true);
    expect(code2).toBe(1006);
  });

  it('lets the client close', async () => {
    const server = createMockRealtimeServer();
    const ws = new server.WebSocket('ws://x/');
    let code: number | undefined;
    ws.onclose = (e) => {
      code = e.code;
    };
    await server.flush();
    ws.close(1000);
    await server.flush();
    expect(code).toBe(1000);
  });
});
