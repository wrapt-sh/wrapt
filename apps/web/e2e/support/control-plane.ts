import { createServer, type Server } from 'node:http';
import { expect, request, type APIRequestContext } from '@playwright/test';

/**
 * The control plane's side of the internal sandbox API (AG6a), played by a journey with the token
 * of the service account `dev/e2e.sh` made for the run. No VM exists: this is how the real
 * server's ingest, stream and coalescing are driven (AG6b H1b).
 */
export async function controlPlane(): Promise<APIRequestContext> {
  const url = process.env.WRAPT_E2E_SANDBOX_URL;
  const token = process.env.WRAPT_E2E_SANDBOX_TOKEN;
  if (!url || !token) throw new Error('WRAPT_E2E_SANDBOX_URL and _TOKEN are set by dev/e2e.sh');
  return request.newContext({
    baseURL: url,
    extraHTTPHeaders: { Authorization: `Bearer ${token}` },
  });
}

/**
 * A real control plane announces its `default` runner profile before it polls (OS4b, ADR-0117
 * section 5); with none announced no thread can start (`409 runner_unconfigured`).
 */
export async function announceDefaultRunner(): Promise<void> {
  const cp = await controlPlane();
  try {
    await post(cp, '/sandbox/runners/default:announce', {
      kind: 'k8s',
      capabilities: { docker_in_thread: 'unprivileged' },
      backend_identity: 'k8s:e2e/default',
    });
  } finally {
    await cp.dispose();
  }
}

/** The provider's `GET /v1/models`, answered 200, where `dev/e2e.sh` points the seat probe. */
export async function serveProviderStub(): Promise<Server> {
  const port = Number(process.env.WRAPT_E2E_PROBE_PORT);
  if (!port) throw new Error('WRAPT_E2E_PROBE_PORT is set by dev/e2e.sh');
  const server = createServer((_request, response) => {
    response.writeHead(200, { 'Content-Type': 'application/json' }).end('{"data":[]}');
  });
  await new Promise<void>((resolve, reject) => {
    server.once('error', reject);
    server.listen(port, '127.0.0.1', resolve);
  });
  return server;
}

export async function post(cp: APIRequestContext, path: string, data: unknown): Promise<unknown> {
  const response = await cp.post(`/api/internal${path}`, {
    data,
    headers: { 'Idempotency-Key': crypto.randomUUID() },
  });
  expect(response.status(), `${path}: ${await response.text()}`).toBe(200);
  return response.json();
}

export interface Command {
  sandbox: string;
  thread: string;
  generation: number;
}

/** Polls the commands until the control plane is told to start the thread. */
export async function startCommand(cp: APIRequestContext, key: string): Promise<Command> {
  for (let attempt = 0; attempt < 20; attempt += 1) {
    const response = await cp.get('/api/internal/sandbox/commands?wait=3s');
    // 204: nothing differs yet (the long poll ended empty).
    if (response.status() === 204) continue;
    expect(response.status(), await response.text()).toBe(200);
    const { commands } = (await response.json()) as { commands: Command[] };
    const found = commands.find((c) => c.thread === key);
    if (found) return found;
  }
  throw new Error(`no start command for ${key}`);
}

export const event = (kind: string, data: Record<string, unknown>, turn = 'tu_1') => ({
  event_id: crypto.randomUUID(),
  at: new Date().toISOString(),
  turn,
  origin: 'chat',
  kind,
  data,
});
