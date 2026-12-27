import { createServer, type Server } from 'node:http';
import { expect, request, test, type APIRequestContext, type Page } from '@playwright/test';
import { createBucket } from './support/accounts.ts';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { bindRepoToDefaultProject, E2E_REPO } from './support/projects.ts';
import { MAYA_STATE, TOM_STATE } from './support/users.ts';

/** A section of the Info panel (opened with `?info=1` or the thread menu). */
const section = (page: Page, title: string) =>
  page.getByRole('complementary', { name: 'Thread info' }).locator('section', {
    has: page.getByRole('heading', { name: title, exact: true }),
  });

test('@THR-FR-1 @THR-FR-30 a thread is started from the composer in a project, its Info edited, shared read-only and finished', async ({
  browser,
}) => {
  test.setTimeout(120_000);
  const stamp = Date.now().toString(36);
  const bucketLabel = `e2e-pool-${stamp}`;
  const mayaContext = await browser.newContext({ storageState: MAYA_STATE });
  const tomContext = await browser.newContext({ storageState: TOM_STATE });
  try {
    const maya = await mayaContext.newPage();
    const tom = await tomContext.newPage();
    await createBucket(mayaContext, bucketLabel);
    // PJ5: a thread starts in the current project (Default here) and checks out its repos, so the
    // repo is bound to it the way Admin > Projects > Repos does.
    const projectName = await bindRepoToDefaultProject(mayaContext);

    // 1. Maya opens Threads from the module rail and starts a thread in the project from the composer.
    await maya.goto('/');
    await maya.getByRole('link', { name: 'Threads', exact: true }).first().click();
    await expect(maya).toHaveURL((url) => url.pathname.startsWith('/default/threads'));
    // New thread is at the top of the list column, beside the filter; `/threads` is its composer.
    await maya.getByRole('button', { name: 'New thread' }).click();
    const box = maya.getByRole('textbox', { name: 'Message for a new thread' });
    await expect(box).toBeVisible();
    await expect(box).toHaveValue('');
    // The project is the current one: its chip sits under the box.
    await expect(maya.getByText(projectName, { exact: true }).first()).toBeVisible();
    await expectNoSeriousA11yViolations(maya);
    const created = maya.waitForResponse(
      (r) => r.request().method() === 'POST' && new URL(r.url()).pathname === '/api/v1/threads',
    );
    await box.fill('Check the links in the docs');
    await box.press('Enter');
    // Only the message and the project go out: the default agent and the rest are left out.
    const body = (await created).request().postDataJSON() as Record<string, unknown>;
    expect(body).toMatchObject({ message: 'Check the links in the docs' });
    expect(body).toHaveProperty('project');
    expect(body).not.toHaveProperty('goal');
    expect(body).not.toHaveProperty('agent');
    await expect(maya).toHaveURL((url) => /^\/default\/threads\/TH-\d+$/.test(url.pathname));
    const key = new URL(maya.url()).pathname.split('/').pop() ?? '';
    const row = (page: Page, group: string) =>
      page
        .getByRole('group', { name: group })
        .locator(`a[href^="/default/threads/${key}?"], a[href="/default/threads/${key}"]`);

    // 2. It is in the Threads group, with one row. There is no sandbox side, so it stays queued or
    // provisioning: the row's glyph says so in its tooltip, and the header pill in text.
    await expect(row(maya, 'Threads')).toBeVisible();
    await expect(
      row(maya, 'Threads').getByRole('img', { name: /^(Queued|Starting)/ }),
    ).toBeVisible();
    await expect(maya.getByText(/Queued|Starting/).first()).toBeVisible();
    await expectNoSeriousA11yViolations(maya);

    // 3. Info is behind the menu and opens in the URL: the project and its repo, no account row,
    // no data sources.
    await expect(maya.getByRole('complementary', { name: 'Thread info' })).toHaveCount(0);
    await maya.getByRole('button', { name: 'Thread actions' }).click();
    await maya.getByRole('menuitem', { name: 'Info' }).click();
    await expect(maya).toHaveURL((url) => url.searchParams.get('info') === '1');
    const info = maya.getByRole('complementary', { name: 'Thread info' });
    await expect(info).toBeVisible();
    await expect(section(maya, 'Project').getByText(projectName)).toBeVisible();
    await expect(section(maya, 'Project').getByText(E2E_REPO)).toBeVisible();
    await expect(section(maya, 'Machine')).toBeVisible();
    await expect(info.getByRole('heading', { name: 'Company data' })).toHaveCount(0);
    await expect(info.getByText('Account', { exact: true })).toHaveCount(0);

    // 4. A context reference.
    const refs = section(maya, 'Context');
    await refs.getByRole('button', { name: 'Add context' }).click();
    await refs.getByRole('combobox', { name: 'Search for a reference' }).fill('T-8');
    await refs.getByRole('option', { name: /T-8/ }).first().click();
    await refs.getByLabel('Note').fill('Start here');
    await refs.getByRole('button', { name: 'Add', exact: true }).click();
    await expect(refs.getByText('Start here')).toBeVisible();

    // 5. Tom as a viewer.
    const members = section(maya, 'Members');
    await members.getByRole('button', { name: 'Add person' }).click();
    await members.getByRole('combobox', { name: 'Person' }).click();
    await maya.getByRole('option', { name: /Tom Becker/ }).click();
    await members.getByRole('combobox', { name: 'Role' }).click();
    await maya.getByRole('option', { name: 'Viewer' }).click();
    await members.getByRole('button', { name: 'Add', exact: true }).click();
    await expect(members.getByText('Tom Becker')).toBeVisible();

    // 6. Tom sees the thread read-only, with the Info panel open from a shared link.
    await tom.goto(`/threads/${key}?info=1`);
    await expect(row(tom, 'Threads')).toBeVisible();
    await expect(section(tom, 'Members').getByText('Maya Lind')).toBeVisible();
    await expect(section(tom, 'Project').getByText(projectName)).toBeVisible();
    await expect(section(tom, 'Context').getByRole('button', { name: 'Add context' })).toHaveCount(
      0,
    );
    await expect(section(tom, 'Members').getByRole('button', { name: 'Add person' })).toHaveCount(
      0,
    );
    await expectNoSeriousA11yViolations(tom);

    // 7. Maya finishes it with a result, straight from the queue: the menu offers Finish on a
    // queued thread, as the lifecycle allows.
    await maya.getByRole('button', { name: 'Thread actions' }).click();
    await maya.getByRole('menuitem', { name: 'Finish…' }).click();
    const finish = maya.getByRole('dialog', { name: 'Finish thread' });
    await finish.getByRole('textbox').fill('Links checked');
    await finish.getByRole('button', { name: 'Finish', exact: true }).click();
    // A finished thread leaves Threads for the collapsed Done group, which opens with its button.
    await expect(row(maya, 'Threads')).toHaveCount(0);
    await maya.getByRole('group', { name: 'Done' }).getByRole('button', { name: /^Done/ }).click();
    await expect(row(maya, 'Done')).toBeVisible();
    // Tom's screen follows.
    await tom.getByRole('group', { name: 'Done' }).getByRole('button', { name: /^Done/ }).click();
    await expect(row(tom, 'Done')).toBeVisible();
  } finally {
    await mayaContext.close();
    await tomContext.close();
  }
});

/**
 * The control plane's side of the internal sandbox API (AG6a), played by the test with the token
 * of the service account `dev/e2e.sh` made for the run. No VM exists: this is how the real
 * server's ingest, stream and coalescing are driven (AG6b H1b).
 */
async function controlPlane(): Promise<APIRequestContext> {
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
 * section 5); with none announced no thread can start (D3). The test plays that announce.
 */
async function announceDefaultRunner(): Promise<void> {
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

test.beforeAll(async () => {
  await announceDefaultRunner();
});

/** The provider's `GET /v1/models`, answered 200, where `dev/e2e.sh` points the seat probe. */
async function serveProviderStub(): Promise<Server> {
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

async function post(cp: APIRequestContext, path: string, data: unknown): Promise<unknown> {
  const response = await cp.post(`/api/internal${path}`, {
    data,
    headers: { 'Idempotency-Key': crypto.randomUUID() },
  });
  expect(response.status(), `${path}: ${await response.text()}`).toBe(200);
  return response.json();
}

interface Command {
  sandbox: string;
  thread: string;
  generation: number;
}

/** Polls the commands until the control plane is told to start the thread. */
async function startCommand(cp: APIRequestContext, key: string): Promise<Command> {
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

const event = (kind: string, data: Record<string, unknown>, turn = 'tu_1') => ({
  event_id: crypto.randomUUID(),
  at: new Date().toISOString(),
  turn,
  origin: 'chat',
  kind,
  data,
});

test('@THR-FR-10 @THR-FR-90 a thread started from the composer shows its steps advancing, streamed text and tool output from the sandbox side, then the final events', async ({
  browser,
}) => {
  test.setTimeout(120_000);
  const stamp = Date.now().toString(36);
  const goal = `Stream check ${stamp}`;
  const mayaContext = await browser.newContext({ storageState: MAYA_STATE });
  const cp = await controlPlane();
  const probe = await serveProviderStub();
  try {
    const maya = await mayaContext.newPage();
    // A credentialed pooled account, so the thread is admitted and a start command is issued.
    const base = process.env.WRAPT_E2E_BASE_URL ?? 'http://localhost:15173';
    const boot = await mayaContext.request.get('/api/v1/bootstrap', { headers: { Origin: base } });
    const bootstrap = (await boot.json()) as { csrf_token: string; user: { id: string } };
    const csrf = bootstrap.csrf_token;
    const headers = { Origin: base, 'X-CSRF-Token': csrf };
    const bucket = await mayaContext.request.post('/api/v1/threads/pool/buckets', {
      headers: { ...headers, 'Idempotency-Key': `e2e-seat-${stamp}` },
      data: {
        label: `e2e-seat-${stamp}`,
        provider: 'anthropic',
        plan: 'Claude Max',
        // A pooled seat waits for the organisation's acceptance, so the seat is Maya's own.
        sharing: 'personal',
        holder_id: bootstrap.user.id,
        slots: 2,
      },
    });
    expect(bucket.status(), await bucket.text()).toBe(201);
    const bucketId = ((await bucket.json()) as { id: string }).id;
    const credential = await mayaContext.request.post(
      `/api/v1/threads/pool/buckets/${bucketId}/credential`,
      {
        headers: { ...headers, 'Idempotency-Key': `e2e-cred-${stamp}` },
        data: { credential_type: 'claude_oauth_token', secret: 'sk-ant-oat01-fictional-e2e-0001' },
      },
    );
    expect([200, 204], await credential.text()).toContain(credential.status());

    // The first message is sent from the composer at `/threads`; the agent answers it below.
    await maya.goto('/threads');
    const box = maya.getByRole('textbox', { name: 'Message for a new thread' });
    await box.fill(goal);
    await box.press('Enter');
    await expect(maya).toHaveURL((url) => /^\/default\/threads\/TH-\d+$/.test(url.pathname));
    const key = new URL(maya.url()).pathname.split('/').pop() ?? '';
    // The message is the thread's first chat message, by Maya.
    await expect(maya.getByText(goal, { exact: true }).first()).toBeVisible();

    // The control plane is told to start it and reports the machine coming up.
    const command = await startCommand(cp, key);
    const sandbox = `/sandbox/${command.sandbox}`;
    const generation = command.generation;
    const report = (transition: string, attempt: number, state: string, extra = {}) => ({
      generation,
      transition,
      attempt,
      state,
      ...extra,
    });
    await post(cp, `${sandbox}/state`, report('claim', 1, 'claiming'));
    await post(
      cp,
      `${sandbox}/state`,
      report('attach', 1, 'attaching', { workspace_ref: 'vol-e2e-1' }),
    );
    await post(
      cp,
      `${sandbox}/state`,
      report('attach', 1, 'booting', {
        machine: { id: 'vm-e2e-1', image: 'wrapt-thread:stable', zone: 'zone-a' },
      }),
    );

    // A step advances while the status stays Starting (the screen polls the detail). The
    // provisioning line is collapsed; a click opens its steps (TC2).
    await maya.getByRole('button', { name: /^Provisioning thread/ }).click();
    const steps = maya.getByRole('list', { name: 'Starting the machine' });
    const startVm = steps.locator('li').filter({ hasText: 'Starting VM' });
    await expect(startVm).not.toHaveAttribute('data-state', 'done');
    await post(cp, `${sandbox}/steps`, {
      generation,
      steps: [{ key: 'start_vm', state: 'done' }],
    });
    await expect(startVm).toHaveAttribute('data-state', 'done');
    await expect(maya.getByText('Starting', { exact: true }).first()).toBeVisible();
    await post(cp, `${sandbox}/steps`, {
      generation,
      steps: [
        { key: 'attach_workspace', state: 'done' },
        { key: 'fetch_repos', state: 'done' },
        { key: 'run_repo_setup', state: 'done' },
        { key: 'start_agent', state: 'done' },
      ],
    });
    await post(
      cp,
      `${sandbox}/state`,
      report('attach', 2, 'ready', {
        machine: { id: 'vm-e2e-1', image: 'wrapt-thread:stable', zone: 'zone-a' },
      }),
    );
    // An idle thread (a finished turn) reads Idle; Waiting for you is for a pending approval.
    await expect(maya.getByText('Idle', { exact: true }).first()).toBeVisible();

    // A turn: three text chunks, then the final message. The chunks are not stored, so the
    // text on screen before the final event proves the stream and coalescing path.
    await post(cp, `${sandbox}/events`, {
      generation,
      events: [event('turn.started', {})],
    });
    for (const text of ['Checking ', 'the links ', 'now.']) {
      await post(cp, `${sandbox}/events`, {
        generation,
        events: [event('message.agent.delta', { msg_id: 'm1', text })],
      });
    }
    await expect(maya.getByText('Checking the links now.')).toBeVisible();
    await post(cp, `${sandbox}/events`, {
      generation,
      events: [
        event('message.agent', { msg_id: 'm1', text: 'Checking the links now. All 12 resolve.' }),
      ],
    });
    await expect(maya.getByText('Checking the links now. All 12 resolve.')).toBeVisible();

    // A shell call: output chunks while it runs, then the final result.
    await post(cp, `${sandbox}/events`, {
      generation,
      events: [
        event('tool.started', {
          call_id: 'c1',
          family: 'shell',
          name: 'bash',
          input: { command: 'ls docs' },
        }),
      ],
    });
    for (const chunk of ['a.md\n', 'b.md\n', 'c.md\n']) {
      await post(cp, `${sandbox}/events`, {
        generation,
        events: [event('tool.output.delta', { call_id: 'c1', chunk })],
      });
    }
    const output = maya.getByLabel('Output');
    await expect(output).toContainText('a.md');
    await expect(output).toContainText('c.md');
    await post(cp, `${sandbox}/events`, {
      generation,
      events: [
        event('tool.completed', {
          call_id: 'c1',
          status: 'ok',
          summary: '3 files',
          exit_code: 0,
          output: 'a.md\nb.md\nc.md\n',
        }),
        event('turn.completed', { status: 'done' }),
      ],
    });
    await expect(maya.getByText('3 files')).toBeVisible();
    await expect(output).toContainText('b.md');
    await expectNoSeriousA11yViolations(maya);
  } finally {
    await cp.dispose();
    probe.close();
    await mayaContext.close();
  }
});
