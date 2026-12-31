import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, request, type IncomingMessage, type Server } from 'node:http';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { startDev, withPlugin } from './dev.ts';

const EXAMPLE = resolve(import.meta.dirname, '../examples/counters');

interface Start {
  person: string;
  plugins: { id: string; version: string; web?: { entry: string; styles: string[] } }[];
}

describe('startDev', () => {
  let folder: string;
  let wrapt: Server;
  let asked: IncomingMessage[];
  let bootstrap: string;
  let dev: Awaited<ReturnType<typeof startDev>>;
  let target: string;
  const log = vi.fn();

  beforeEach(async () => {
    folder = mkdtempSync(join(tmpdir(), 'plugin-dev-'));
    cpSync(EXAMPLE, folder, { recursive: true });
    writeFileSync(join(folder, 'web/tsconfig.json'), '{}');
    asked = [];
    bootstrap = JSON.stringify({
      person: 'Maya Lind',
      plugins: [
        { id: 'tasks', version: '1.0.0' },
        { id: 'counters', version: '1.0.0' },
      ],
    });
    wrapt = createServer((req, res) => {
      asked.push(req);
      const page = req.url === '/counters';
      res.setHeader('Content-Type', page ? 'text/html' : 'application/json');
      res.setHeader('Content-Security-Policy', "script-src 'self'");
      if (req.url === '/api/v1/bootstrap') res.end(bootstrap);
      else res.end(page ? '<html><head></head><body></body></html>' : '{"from":"wrapt"}');
    });
    wrapt.on('upgrade', (req, socket) => {
      asked.push(req);
      socket.write(
        'HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n',
      );
      socket.on('data', (data: Buffer) => socket.end(`echo ${data.toString()}`));
    });
    await new Promise<void>((done) => wrapt.listen(0, '127.0.0.1', done));
    const address = wrapt.address();
    target = `http://127.0.0.1:${String(typeof address === 'object' ? address?.port : 0)}`;
    dev = await startDev({ root: join(folder, 'web'), wrapt: target, port: 0, log });
  });
  afterEach(async () => {
    await dev.close();
    wrapt.closeAllConnections();
    wrapt.close();
    rmSync(folder, { recursive: true, force: true });
    log.mockReset();
  });

  const start = async () => (await (await fetch(`${dev.url}/api/v1/bootstrap`)).json()) as Start;

  it('names the plugin as it was built, and serves its files', async () => {
    const { person, plugins } = await start();
    expect(person).toBe('Maya Lind');
    expect(plugins.map((p) => [p.id, p.version])).toEqual([
      ['tasks', '1.0.0'],
      ['counters', '1.0.0-dev.1'],
    ]);
    const web = plugins[1]?.web;
    expect(web?.entry).toMatch(/^\/plugins\/counters\/1\.0\.0-dev\.1\/entry-/);
    for (const [file, type] of [
      [web?.entry, 'text/javascript'],
      [web?.styles[0], 'text/css'],
    ]) {
      const answer = await fetch(`${dev.url}${file ?? ''}`);
      expect([answer.status, answer.headers.get('content-type')]).toEqual([200, type]);
    }
    const missing = await fetch(`${dev.url}/plugins/counters/1.0.0-dev.1/other.js`);
    expect(missing.status).toBe(404);
    expect(asked.map((req) => req.url)).toEqual(['/api/v1/bootstrap']);
  });

  it('adds the reload script to pages, and keeps the security policy', async () => {
    const page = await fetch(`${dev.url}/counters`, { headers: { Accept: 'text/html' } });
    expect(await page.text()).toContain('<script src="/__plugin-dev/reload.js"></script></head>');
    expect(page.headers.get('content-security-policy')).toBe("script-src 'self'");
    expect(await (await fetch(`${dev.url}/api/v1/counters`)).text()).toBe('{"from":"wrapt"}');
  });

  it('builds again after a change and says so to the pages; a mistake keeps the last build', async () => {
    const events = await fetch(`${dev.url}/__plugin-dev/events`);
    const reader = events.body?.pipeThrough(new TextDecoderStream()).getReader();
    await reader?.read();
    const file = join(folder, 'web/Counter.tsx');
    const text = readFileSync(file, 'utf8');

    writeFileSync(file, `${text}\nconst broken = ;`);
    await vi.waitFor(() => {
      expect(log).toHaveBeenLastCalledWith(expect.stringContaining('Counter.tsx'));
    }, 5000);
    expect((await start()).plugins[1]?.version).toBe('1.0.0-dev.1');

    writeFileSync(file, text);
    expect((await reader?.read())?.value).toBe('data: built\n\n');
    expect((await start()).plugins[1]?.version).toBe('1.0.0-dev.3');
    await reader?.cancel();
  });

  it('sends the address of Wrapt as the origin of its own pages only', async () => {
    const origins = async (origin: string) => {
      await fetch(`${dev.url}/api/v1/counters`, { method: 'POST', headers: { Origin: origin } });
      return asked.at(-1)?.headers.origin;
    };
    expect(await origins(dev.url)).toBe(target);
    expect(await origins('https://other.example')).toBe('https://other.example');
  });

  it('answers only under the name of this computer', async () => {
    const { port } = new URL(dev.url);
    const status = await new Promise((done) =>
      request({ port, host: '127.0.0.1', headers: { host: `other.example:${port}` } }, (res) => {
        done(res.resume().statusCode);
      }).end(),
    );
    expect(status).toBe(403);
    expect(asked).toEqual([]);
  });

  it('passes live connections on', async () => {
    const { port } = new URL(dev.url);
    const said = await new Promise<string>((done) => {
      request({
        port,
        host: '127.0.0.1',
        path: '/api/v1/ws',
        headers: {
          host: `localhost:${port}`,
          connection: 'Upgrade',
          upgrade: 'websocket',
          origin: dev.url,
        },
      })
        .on('upgrade', (_res, socket) => {
          socket.on('data', (data: Buffer) => {
            done(data.toString());
          });
          socket.write('hello');
        })
        .end();
    });
    expect(said).toBe('echo hello');
    expect(asked[0]?.headers.origin).toBe(target);
  });

  it('says so when Wrapt gives no good answer', async () => {
    bootstrap = 'not json';
    const answer = await fetch(`${dev.url}/api/v1/bootstrap`);
    expect(answer.status).toBe(502);
    expect((await fetch(`${dev.url}/api/v1/counters`)).status).toBe(200);
  });
});

it('adds the plugin to a start that has none', () => {
  const plugin = { id: 'a', name: 'A', version: '1.0.0' };
  expect(withPlugin({ person: 'Maya Lind' }, plugin)).toEqual({
    person: 'Maya Lind',
    plugins: [plugin],
  });
});
