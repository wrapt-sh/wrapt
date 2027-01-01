import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeGateway, APP_ORIGIN } from '../test/gateway';
import { ConsoleConnection, ConsoleTicketError } from './ConsoleConnection';
import type { ConsoleTicket, GatewayFrame } from './frames';

const ticket: ConsoleTicket = {
  url: 'wss://console.wrapt.example/console',
  ticket: 'fresh',
  expires_in: 60,
  mode: 'interactive',
};
const gateway = fakeGateway();
beforeAll(() => {
  gateway.server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  gateway.server.close();
});
const live: ConsoleConnection[] = [];
function connect(options: Partial<ConstructorParameters<typeof ConsoleConnection>[0]> = {}) {
  const connection = new ConsoleConnection({ threadKey: 'TH-1', ...options });
  live.push(connection);
  connection.connect();
  return connection;
}
beforeEach(() => {
  vi.stubGlobal('location', new URL(APP_ORIGIN));
});
afterEach(() => {
  live.forEach((connection) => {
    connection.dispose();
  });
  live.length = 0;
  gateway.reset();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('console wire protocol', () => {
  it('gets a ticket through the API client, connects with the subprotocol, and sends binary both ways', async () => {
    let socket: WebSocket | undefined;
    const createWebSocket = vi.fn((url: string, protocol: string) => {
      socket = new WebSocket(url, protocol);
      return socket;
    });
    const connection = connect({ createWebSocket });
    const output = vi.fn();
    connection.on('output', output);
    await vi.waitFor(() => {
      expect(connection.state).toBe('open');
    });
    expect(gateway.tickets).toEqual(['single-use-1']);
    expect(createWebSocket).toHaveBeenCalledWith(
      `${ticket.url}?ticket=single-use-1`,
      'harness.console.v1',
    );
    expect(socket?.binaryType).toBe('arraybuffer');
    const bytes = new Uint8Array([0, 27, 255, 10]);
    gateway.send(bytes);
    await vi.waitFor(() => {
      expect(output).toHaveBeenCalledWith(bytes);
    });
    expect(connection.sendInput('echo hello\r')).toBe(true);
    expect(connection.sendInput(bytes)).toBe(true);
    await vi.waitFor(() => {
      expect(gateway.received).toHaveLength(2);
    });
    expect(gateway.received[0]).toEqual(new TextEncoder().encode('echo hello\r'));
    expect(gateway.received[1]).toEqual(bytes);
  });

  it('blocks read-only input and applies live mode frames', async () => {
    gateway.setMode('read-only');
    const connection = connect();
    const mode = vi.fn();
    connection.on('mode', mode);
    await vi.waitFor(() => {
      expect(connection.state).toBe('open');
    });
    expect(connection.sendInput('blocked')).toBe(false);
    expect(connection.resize(80, 24)).toBe(false);
    gateway.send({ t: 'mode', readOnly: false });
    await vi.waitFor(() => {
      expect(connection.interactive).toBe(true);
    });
    gateway.send({ t: 'mode', readOnly: true });
    await vi.waitFor(() => {
      expect(connection.interactive).toBe(false);
    });
    expect(mode).toHaveBeenLastCalledWith({ t: 'mode', readOnly: true });
    expect(connection.sendInput('still blocked')).toBe(false);
    expect(gateway.received).toEqual([]);
  });

  it('dispatches status and exit, sends window and ping frames, and ignores malformed frames', async () => {
    const connection = connect();
    const status = vi.fn();
    const exit = vi.fn();
    connection.on('status', status);
    connection.on('exit', exit);
    await vi.waitFor(() => {
      expect(connection.state).toBe('open');
    });
    const frame: GatewayFrame = {
      t: 'status',
      driver: 'none',
      viewers: [{ user: '@mo', mode: 'interactive' }],
      windows: ['agent', 'shell'],
      sizedBy: '@mo',
    };
    gateway.send(frame);
    gateway.connections[0]?.client.send('{not-json');
    gateway.connections[0]?.client.send('{"t":"mode","readOnly":"false"}');
    await vi.waitFor(() => {
      expect(status).toHaveBeenCalledWith(frame);
    });
    expect(connection.interactive).toBe(true);
    expect(connection.selectWindow('shell')).toBe(true);
    expect(connection.selectWindow('bad:window')).toBe(false);
    connection.ping();
    await vi.waitFor(() => {
      expect(gateway.received).toEqual(['{"t":"window","name":"shell"}', '{"t":"ping"}']);
    });
    gateway.send({ t: 'exit', code: 0 });
    await vi.waitFor(() => {
      expect(exit).toHaveBeenCalledWith({ t: 'exit', code: 0 });
    });
    expect(connection.state).toBe('reconnecting');
  });

  it('opens and closes tabs on an interactive connection only (OS5c-3 D3)', async () => {
    const connection = connect();
    await vi.waitFor(() => {
      expect(connection.state).toBe('open');
    });
    expect(connection.openWindow()).toBe(true);
    expect(connection.closeWindow('shell-2')).toBe(true);
    expect(connection.closeWindow('bad:name')).toBe(false);
    expect(connection.closeWindow('')).toBe(false);
    await vi.waitFor(() => {
      expect(gateway.received).toEqual([
        '{"t":"window_open"}',
        '{"t":"window_close","name":"shell-2"}',
      ]);
    });
    gateway.send({ t: 'mode', readOnly: true });
    await vi.waitFor(() => {
      expect(connection.interactive).toBe(false);
    });
    expect(connection.openWindow()).toBe(false);
    expect(connection.closeWindow('shell')).toBe(false);
    expect(gateway.received).toHaveLength(2);
  });

  it('reports the selected frame and asks for that window after a reconnect', async () => {
    const connection = connect();
    const selected = vi.fn();
    connection.on('selected', selected);
    await vi.waitFor(() => {
      expect(connection.state).toBe('open');
    });
    gateway.send({ t: 'selected', window: 'shell-2' });
    await vi.waitFor(() => {
      expect(selected).toHaveBeenCalledWith({ t: 'selected', window: 'shell-2' });
    });
    expect(gateway.received).toEqual([]);
    gateway.close();
    await vi.waitFor(() => {
      expect(connection.state).toBe('reconnecting');
    });
    connection.retry();
    await vi.waitFor(() => {
      expect(gateway.received).toEqual(['{"t":"window","name":"shell-2"}']);
    });
  });

  it('shows catching_up until terminal output resumes', async () => {
    const connection = connect();
    await vi.waitFor(() => {
      expect(connection.state).toBe('open');
    });
    gateway.send({ t: 'catching_up' });
    await vi.waitFor(() => {
      expect(connection.state).toBe('catching_up');
    });
    expect(connection.sendInput('no buffering')).toBe(false);
    gateway.send({ t: 'pong' });
    expect(connection.state).toBe('catching_up');
    gateway.send(new Uint8Array([65]));
    await vi.waitFor(() => {
      expect(connection.state).toBe('open');
    });
  });

  it.each(['forbidden', 'thread_suspended'] as const)(
    '%s stops retries; manual retry starts with a fresh ticket',
    async (code) => {
      const connection = connect();
      await vi.waitFor(() => {
        expect(connection.state).toBe('open');
      });
      vi.useFakeTimers();
      gateway.send({ t: 'error', code });
      await vi.waitFor(() => {
        expect(connection.state).toBe('stopped');
      });
      await vi.advanceTimersByTimeAsync(20000);
      expect(gateway.tickets).toHaveLength(1);
      connection.retry();
      await vi.waitFor(() => {
        expect(connection.state).toBe('open');
      });
      expect(gateway.tickets).toHaveLength(2);
    },
  );

  it.each(['session_ended', 'gateway_restart', 'unavailable'] as const)(
    '%s retries; input typed offline is never replayed',
    async (code) => {
      const connection = connect();
      await vi.waitFor(() => {
        expect(connection.state).toBe('open');
      });
      vi.useFakeTimers();
      gateway.send({ t: 'error', code });
      await vi.waitFor(() => {
        expect(connection.state).toBe('reconnecting');
      });
      expect(connection.sendInput('lost keys')).toBe(false);
      await vi.advanceTimersByTimeAsync(250);
      await vi.waitFor(() => {
        expect(connection.state).toBe('open');
      });
      expect(gateway.tickets).toHaveLength(2);
      expect(gateway.received).toEqual([]);
      connection.sendInput('new keys');
      await vi.waitFor(() => {
        expect(gateway.received).toEqual([new TextEncoder().encode('new keys')]);
      });
    },
  );

  it.each([403, 404, 409])('HTTP %s from the ticket endpoint stops retries', async (status) => {
    gateway.setTicketStatus(status);
    const connection = connect();
    await vi.waitFor(() => {
      expect(connection.state).toBe('stopped');
    });
    expect(gateway.connections).toHaveLength(0);
  });

  it('deduplicates sizes per connection and refuses invalid sizes', async () => {
    const connection = connect();
    await vi.waitFor(() => {
      expect(connection.state).toBe('open');
    });
    expect(connection.resize(80, 24)).toBe(true);
    expect(connection.resize(80, 24)).toBe(false);
    expect(connection.resize(0, 24)).toBe(false);
    expect(connection.resize(80, 1001)).toBe(false);
    expect(connection.resize(80.5, 24)).toBe(false);
    expect(connection.resize(100, 24)).toBe(true);
    await vi.waitFor(() => {
      expect(gateway.received).toHaveLength(2);
    });
  });
});

describe('retry lifecycle', () => {
  it('restores the selected window and sends the current size after reconnect', async () => {
    const connection = connect();
    await vi.waitFor(() => {
      expect(connection.state).toBe('open');
    });
    connection.selectWindow('shell');
    connection.resize(80, 24);
    await vi.waitFor(() => {
      expect(gateway.received).toHaveLength(2);
    });
    gateway.received.length = 0;
    gateway.close();
    await vi.waitFor(() => {
      expect(connection.state).toBe('reconnecting');
    });
    connection.retry();
    await vi.waitFor(() => {
      expect(connection.state).toBe('open');
    });
    expect(connection.resize(80, 24)).toBe(true);
    await vi.waitFor(() => {
      expect(gateway.received).toEqual([
        '{"t":"window","name":"shell"}',
        '{"t":"resize","cols":80,"rows":24}',
      ]);
    });
  });

  it('uses an injectable timer and does no work until connect', async () => {
    const getTicket = vi.fn(() => Promise.reject(new ConsoleTicketError(503)));
    const cancel = vi.fn();
    const schedule = vi.fn<
      NonNullable<ConstructorParameters<typeof ConsoleConnection>[0]['schedule']>
    >(() => cancel);
    const connection = new ConsoleConnection({ threadKey: 'TH-1', getTicket, schedule });
    live.push(connection);
    expect(getTicket).not.toHaveBeenCalled();
    connection.connect();
    await vi.waitFor(() => {
      expect(schedule).toHaveBeenCalledWith(expect.any(Function), 250);
    });
    connection.dispose();
    expect(cancel).toHaveBeenCalledOnce();
  });

  it('backs off 250 ms doubling to 5 s and obtains a fresh ticket on every attempt', async () => {
    vi.useFakeTimers();
    const getTicket = vi.fn(() => Promise.reject(new ConsoleTicketError(503)));
    const connection = connect({ getTicket });
    await vi.advanceTimersByTimeAsync(0);
    expect(getTicket).toHaveBeenCalledTimes(1);
    for (const [index, delay] of [250, 500, 1000, 2000, 4000, 5000, 5000].entries()) {
      await vi.advanceTimersByTimeAsync(delay - 1);
      expect(getTicket).toHaveBeenCalledTimes(index + 1);
      await vi.advanceTimersByTimeAsync(1);
      expect(getTicket).toHaveBeenCalledTimes(index + 2);
    }
    connection.dispose();
    await vi.advanceTimersByTimeAsync(10000);
    expect(getTicket).toHaveBeenCalledTimes(8);
  });

  it('stops with the reason the server gives when it refuses a ticket for one', async () => {
    const reason = 'The terminal opens after the next start of this thread\u2019s machine.';
    const getTicket = vi.fn(() => Promise.reject(new ConsoleTicketError(409, reason)));
    const connection = connect({ getTicket });
    const error = vi.fn();
    connection.on('error', error);
    await vi.waitFor(() => {
      expect(connection.state).toBe('stopped');
    });
    expect(error).toHaveBeenCalledWith(expect.objectContaining({ status: 409, reason }));
    expect(getTicket).toHaveBeenCalledTimes(1);
  });

  it('reads the reason from the answer of the API', async () => {
    gateway.setTicketStatus(409, 'Close a terminal and try again.');
    const connection = connect();
    const error = vi.fn();
    connection.on('error', error);
    await vi.waitFor(() => {
      expect(connection.state).toBe('stopped');
    });
    expect(error).toHaveBeenCalledWith(
      expect.objectContaining({ reason: 'Close a terminal and try again.' }),
    );
  });

  it('does not connect after disposal or allow a stale ticket to replace a newer retry', async () => {
    let resolveOld: ((ticket: ConsoleTicket) => void) | undefined;
    const first = new Promise<ConsoleTicket>((resolve) => {
      resolveOld = resolve;
    });
    const getTicket = vi.fn().mockReturnValueOnce(first).mockResolvedValue(ticket);
    const connection = connect({ getTicket });
    connection.retry();
    await vi.waitFor(() => {
      expect(connection.state).toBe('open');
    });
    resolveOld?.({ ...ticket, ticket: 'stale' });
    await Promise.resolve();
    expect(gateway.connections).toHaveLength(1);
    connection.dispose();
    connection.retry();
    expect(getTicket).toHaveBeenCalledTimes(2);
  });
});
