import { randomBytes } from 'node:crypto';
import { mkdtempSync, rmSync } from 'node:fs';
import { createServer as createHttpServer, type Server } from 'node:http';
import { connect, type AddressInfo, type Socket } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createLogger, createServer, type ViteDevServer } from 'vite';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { checkProxyLog, readRecords } from './e2e-proxy-check.ts';
import { judgeWsConnection, wsProxyRecorder, type WsObservations } from '../vite-proxy-errors.ts';

function obs(over: Partial<WsObservations>): WsObservations {
  return { upgraded: true, errors: [], browserEndedWhileWritable: false, ...over };
}
const b = (code: string) => ({ leg: 'backend' as const, code });
const w = (code: string) => ({ leg: 'browser' as const, code });

describe('judgeWsConnection', () => {
  it('browser and backend ECONNRESET after the upgrade is a teardown', () => {
    expect(judgeWsConnection(obs({ errors: [b('ECONNRESET'), w('ECONNRESET')] })).verdict).toBe(
      'teardown',
    );
  });
  it('backend ECONNRESET then EPIPE with a browser ECONNRESET is a teardown', () => {
    expect(
      judgeWsConnection(obs({ errors: [b('ECONNRESET'), b('EPIPE'), w('ECONNRESET')] })).verdict,
    ).toBe('teardown');
  });
  it('browser FIN first then backend ECONNRESET is a teardown', () => {
    expect(
      judgeWsConnection(obs({ errors: [b('ECONNRESET')], browserEndedWhileWritable: true }))
        .verdict,
    ).toBe('teardown');
  });
  it('backend ECONNRESET with the browser still open is an error', () => {
    expect(judgeWsConnection(obs({ errors: [b('ECONNRESET')] })).verdict).toBe('error');
  });
  it('ECONNREFUSED before the upgrade is an error', () => {
    expect(judgeWsConnection(obs({ upgraded: false, errors: [b('ECONNREFUSED')] })).verdict).toBe(
      'error',
    );
  });
  it('ECONNRESET before the upgrade is an error', () => {
    expect(
      judgeWsConnection(obs({ upgraded: false, errors: [b('ECONNRESET'), w('ECONNRESET')] }))
        .verdict,
    ).toBe('error');
  });
  it('ETIMEDOUT after the upgrade is an error', () => {
    expect(judgeWsConnection(obs({ errors: [b('ETIMEDOUT'), w('ECONNRESET')] })).verdict).toBe(
      'error',
    );
  });
});

// A fresh handshake nonce per run (RFC 6455 §4.1): 16 random bytes, base64.
const UPGRADE =
  'GET /api/v1/ws HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n' +
  `Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: ${randomBytes(16).toString('base64')}\r\n\r\n`;
const SWITCHING =
  'HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n';

describe('wsProxyRecorder with a real Vite dev server', () => {
  let dir = '';
  let recordFile = '';
  let vite: ViteDevServer | undefined;
  let backend: Server | undefined;
  const sockets = new Set<Socket>();
  let viteLog = '';
  let backendSockets: Socket[] = [];

  beforeEach(() => {
    dir = mkdtempSync(join(tmpdir(), 'wrapt-proxy-'));
    recordFile = join(dir, 'records.jsonl');
    viteLog = '';
    backendSockets = [];
  });

  afterEach(async () => {
    for (const s of sockets) s.destroy();
    sockets.clear();
    for (const s of backendSockets) s.destroy();
    await vite?.close();
    vite = undefined;
    const stopping = backend;
    if (stopping)
      await new Promise<void>((r) =>
        stopping.close(() => {
          r();
        }),
      );
    backend = undefined;
    rmSync(dir, { recursive: true, force: true });
  });

  async function startBackend(onUpgrade: (s: Socket) => void): Promise<string> {
    backend = createHttpServer();
    backend.on('upgrade', (_req, socket: Socket) => {
      backendSockets.push(socket);
      socket.on('error', () => {});
      socket.write(SWITCHING);
      onUpgrade(socket);
    });
    const server = backend;
    await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
    return `http://127.0.0.1:${String((server.address() as AddressInfo).port)}`;
  }

  async function closedPort(): Promise<string> {
    const s = createHttpServer();
    await new Promise<void>((r) => s.listen(0, '127.0.0.1', r));
    const port = (s.address() as AddressInfo).port;
    await new Promise<void>((r) =>
      s.close(() => {
        r();
      }),
    );
    return `http://127.0.0.1:${String(port)}`;
  }

  async function startVite(target: string): Promise<number> {
    const logger = createLogger('info', { allowClearScreen: false });
    logger.error = (msg) => {
      viteLog += `${msg}\n`;
    };
    logger.warn = (msg) => {
      viteLog += `${msg}\n`;
    };
    logger.info = () => {};
    vite = await createServer({
      configFile: false,
      root: dir,
      logLevel: 'info',
      customLogger: logger,
      server: {
        host: '127.0.0.1',
        port: 0,
        hmr: false,
        proxy: {
          '/api': { target, ws: true, changeOrigin: false, configure: wsProxyRecorder(recordFile) },
        },
      },
    });
    await vite.listen();
    const http = vite.httpServer;
    if (!http) throw new Error('no http server');
    return (http.address() as AddressInfo).port;
  }

  function client(port: number): Promise<Socket> {
    return new Promise((resolve) => {
      const s = connect(port, '127.0.0.1');
      sockets.add(s);
      s.on('error', () => {});
      s.once('connect', () => s.write(UPGRADE));
      let buf = '';
      const onData = (d: Buffer) => {
        buf += d.toString('latin1');
        if (buf.includes('\r\n\r\n')) {
          s.off('data', onData);
          resolve(s);
        }
      };
      s.on('data', onData);
    });
  }

  const records = () => readRecords(recordFile);
  const waitRecord = () =>
    vi.waitFor(
      () => {
        expect(records().length).toBeGreaterThan(0);
      },
      { timeout: 5000 },
    );

  it('a reset at teardown is recorded as teardown and the check passes', async () => {
    const target = await startBackend((s) => {
      s.on('end', () => s.resetAndDestroy());
      s.on('close', () => s.resetAndDestroy());
    });
    const port = await startVite(target);
    const c = await client(port);
    c.resetAndDestroy();
    await waitRecord();
    // The backend can reset again after the browser socket closed (a late record), so wait until
    // every Vite log line has its recorded error.
    const count = (leg: string) =>
      records()
        .flatMap((r) => r.errors ?? [])
        .filter((e) => e.leg === leg).length;
    const lines = (re: RegExp) => (viteLog.match(re) ?? []).length;
    await vi.waitFor(
      () => {
        expect(lines(/ws proxy error/g)).toBeGreaterThan(0);
        expect(lines(/ws proxy error/g)).toBe(count('backend'));
        expect(lines(/ws proxy socket error/g)).toBe(count('browser'));
      },
      { timeout: 5000 },
    );
    const recs = records();
    expect(recs.every((r) => r.verdict === 'teardown')).toBe(true);
    const result = checkProxyLog(viteLog, recs);
    expect(result.problems).toEqual([]);
    expect(result.ok).toBe(true);
  });

  it('a backend reset while the browser is open is an error', async () => {
    const target = await startBackend((s) => setTimeout(() => s.resetAndDestroy(), 50));
    const port = await startVite(target);
    const c = await client(port);
    c.on('end', () => c.end());
    await waitRecord();
    await vi.waitFor(
      () => {
        expect(viteLog).toMatch(/ws proxy error/);
      },
      { timeout: 5000 },
    );
    const recs = records();
    expect(recs[0]?.verdict).toBe('error');
    expect(checkProxyLog(viteLog, recs).ok).toBe(false);
  });

  it('a backend that is down is an error', async () => {
    const port = await startVite(await closedPort());
    const c = connect(port, '127.0.0.1');
    sockets.add(c);
    c.on('error', () => {});
    c.once('connect', () => c.write(UPGRADE));
    await waitRecord();
    await vi.waitFor(
      () => {
        expect(viteLog).toMatch(/ws proxy error/);
      },
      { timeout: 5000 },
    );
    const recs = records();
    expect(recs[0]?.verdict).toBe('error');
    expect(checkProxyLog(viteLog, recs).ok).toBe(false);
  });

  it('an http proxy error fails the check', async () => {
    const port = await startVite(await closedPort());
    const res = await fetch(`http://127.0.0.1:${String(port)}/api/v1/bootstrap`);
    expect(res.status).toBe(502);
    await vi.waitFor(
      () => {
        expect(viteLog).toMatch(/http proxy error/);
      },
      { timeout: 5000 },
    );
    expect(checkProxyLog(viteLog, records()).ok).toBe(false);
  });
});
