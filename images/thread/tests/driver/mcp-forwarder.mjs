// Test double for threadd's loopback MCP forwarder. Only this process holds the Wrapt bearer.
// startForwarder defaults to 127.0.0.1:874; WRAPT_TEST_MCP_PORT is an offline-test override.
// A private Unix control socket accepts {t:"rotate_token",token:"fictional-..."} (empty scrubs).
// An upstream 401 uses refreshToken once, then retries once. With no test credential issuer
// configured (the image cases), it answers 503, never OAuth discovery.
import http from 'node:http';
import https from 'node:https';
import { createConnection, createServer } from 'node:net';
import { chmod, readFile, rm } from 'node:fs/promises';
import { createInterface } from 'node:readline';

const requestHeaders = ['content-type', 'accept', 'last-event-id', 'user-agent', 'traceparent', 'tracestate'];
const responseHeaders = ['content-type', 'cache-control'];
const tokenValid = token => typeof token === 'string' && (token === '' || /^[A-Za-z0-9._~+/=-]+$/.test(token));
// Node's IncomingMessage lowercases names. Preserve the complete MCP protocol namespace in
// both directions (including stateless Mcp-Method/Mcp-Name), plus only the explicit HTTP fields.
const pick = (headers, allowed) => Object.fromEntries(Object.entries(headers)
  .filter(([key]) => allowed.includes(key) || key.startsWith('mcp-')));

export async function startForwarder({ port = Number(process.env.WRAPT_TEST_MCP_PORT ?? 874),
  token = process.env.WRAPT_TOKEN ?? '', upstream = process.env.WRAPT_MCP_URL ?? '',
  envFile = '/etc/wrapt/agent.env', controlPath, refreshToken = async () => null } = {}) {
  if (!tokenValid(token)) throw new Error('invalid initial forwarder token');
  let currentToken = token;
  const controls = new Set();
  async function currentUpstream() {
    if (envFile) {
      try {
        const lines = (await readFile(envFile, 'utf8')).split('\n').filter(line => line.startsWith('WRAPT_MCP_URL='));
        return lines.length ? lines.at(-1).slice('WRAPT_MCP_URL='.length) : '';
      } catch (error) { if (error.code !== 'ENOENT') throw error; }
    }
    return upstream;
  }
  const unavailable = res => {
    if (res.headersSent) res.destroy();
    else { res.writeHead(503, { 'content-type': 'text/plain' }); res.end('Wrapt MCP credentials or upstream unavailable\n'); }
  };
  const server = http.createServer(async (req, res) => {
    const host = req.headers.host;
    const boundPort = server.address().port;
    if (req.headers.origin !== undefined || ![`127.0.0.1:${boundPort}`, `localhost:${boundPort}`].includes(host)) {
      res.writeHead(403); res.end(); return;
    }
    if (req.url.split('?')[0] !== '/mcp') { res.writeHead(404); res.end(); return; }
    try {
      const bearer = currentToken;
      const destination = await currentUpstream();
      if (!bearer || !destination) { unavailable(res); return; }
      const target = new URL(destination);
      if (!['http:', 'https:'].includes(target.protocol) || target.username || target.password) { unavailable(res); return; }
      const query = req.url.indexOf('?');
      if (query !== -1) target.search = req.url.slice(query);
      // Retain the small MCP request for a single auth retry; responses, including SSE, stream.
      const chunks = [];
      for await (const chunk of req) chunks.push(chunk);
      const body = Buffer.concat(chunks);
      const forward = (bearer, retried = false) => {
        const outgoing = (target.protocol === 'https:' ? https : http).request(target, {
          method: req.method, headers: { ...pick(req.headers, requestHeaders), authorization: `Bearer ${bearer}` },
        }, response => {
          if (response.statusCode === 401) {
            response.resume();
            if (retried) { unavailable(res); return; }
            void (async () => {
              try {
                const fresh = currentToken !== bearer ? currentToken : await refreshToken();
                if (!fresh) { unavailable(res); return; }
                rotateToken(fresh);
                if (!res.destroyed) forward(fresh, true);
              } catch { unavailable(res); }
            })();
            return;
          }
          res.writeHead(response.statusCode, pick(response.headers, responseHeaders));
          res.flushHeaders();
          response.on('error', () => res.destroy());
          response.pipe(res);
        });
        outgoing.on('error', () => unavailable(res));
        req.on('aborted', () => outgoing.destroy());
        res.on('close', () => outgoing.destroy());
        outgoing.end(body);
      };
      forward(bearer);
    } catch { unavailable(res); }
  });
  const rotateToken = token => {
    if (!tokenValid(token)) throw new Error('invalid rotated forwarder token');
    currentToken = token;
  };
  let control;
  try {
    await new Promise((resolve, reject) => { server.once('error', reject); server.listen(port, '127.0.0.1', resolve); });
    if (controlPath) {
      control = createServer(socket => {
        controls.add(socket);
        socket.on('close', () => controls.delete(socket));
        socket.on('error', () => {});
        createInterface({ input: socket }).on('line', raw => {
          try {
            const message = JSON.parse(raw);
            if (message.t === 'rotate_token') rotateToken(message.token);
            else if (message.t !== 'ping') throw new Error('unknown control message');
            socket.end('{"ok":true}\n');
          } catch { socket.end('{"ok":false}\n'); }
        });
      });
      await new Promise((resolve, reject) => { control.once('error', reject); control.listen(controlPath, resolve); });
      await chmod(controlPath, 0o600);
    }
  } catch (error) {
    server.closeAllConnections(); server.close(); control?.close();
    throw error;
  }
  return {
    url: `http://127.0.0.1:${server.address().port}/mcp`, rotateToken,
    async close() {
      for (const socket of controls) socket.destroy();
      await Promise.all([
        new Promise(resolve => { server.closeAllConnections(); server.close(resolve); }),
        control ? new Promise(resolve => control.close(resolve)) : Promise.resolve(),
      ]);
      if (controlPath) await rm(controlPath, { force: true });
    },
  };
}

export function controlForwarder(path, message) {
  return new Promise((resolve, reject) => {
    const socket = createConnection(path);
    socket.setTimeout(5000, () => socket.destroy(new Error('forwarder control timed out')));
    socket.on('error', reject);
    socket.on('connect', () => socket.write(`${JSON.stringify(message)}\n`));
    let answer = '';
    socket.on('data', chunk => { answer += chunk; });
    socket.on('end', () => {
      try {
        const result = JSON.parse(answer);
        if (!result.ok) throw new Error('forwarder refused control message');
        resolve(result);
      } catch (error) { reject(error); }
    });
  });
}
