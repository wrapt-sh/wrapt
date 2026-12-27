import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockState } from '@/mocks/state';
import { mockThreads } from '@/mocks/threads';
import { open, server, setupThreadsWorld } from './harness';

/*
 * Admin > Account pool (D11, E5; moved from the Threads tab of AG6b E2): the table, the pills,
 * "Used by", the meters, the pooled badge and the counts line, the account actions, and the D16
 * fixes: check feedback, the acceptance prompt, and the unfinished or removed account.
 */
setupThreadsWorld();
/** The owner's acceptance of shared logins (ADR-0054), recorded for the tests that do not look at it. */
const accept = () => {
  mockThreads.acceptances.push({
    id: 'a1',
    accepted_by: MOCK_USERS[0]?.user.id ?? '',
    accepted_at: '2026-10-25T10:00:00.000Z',
    note: 'Accepted',
    reference: 'N-1',
  });
};
beforeEach(() => {
  accept();
});
afterEach(() => {
  server.resetHandlers();
});

const TOM = { user: 1 };
const POOL = '/admin/threads.pool';

const table = async () => screen.findByRole('table');
const rowOf = async (label: string) => {
  const t = await table();
  const row = within(t)
    .getAllByRole('row')
    .find((r) => within(r).queryByText(label) !== null);
  if (!row) throw new Error(`no row ${label}: ${t.textContent}`);
  return within(row);
};
const bucket = (label: string) => {
  const found = [...mockThreads.buckets.values()].find((b) => b.label === label);
  if (!found) throw new Error(label);
  return found;
};

describe('the table', () => {
  it('lists the accounts with plan, status and the counts line', async () => {
    await open(POOL);
    const claude1 = await rowOf('claude-pool-01');
    expect(claude1.getByText('Claude Max')).toBeVisible();
    expect(claude1.getByText('claude-1@acme.example')).toBeVisible();
    expect(await screen.findByText(/\d+ free · \d+ in use · \d+ cooling down/)).toBeVisible();
  });

  it('labels each status', async () => {
    bucket('claude-pool-04').status = 'unhealthy';
    bucket('codex-pool-01').status = 'disabled';
    bucket('codex-pool-02').status = 'draining';
    await open(POOL);
    expect((await rowOf('claude-pool-04')).getByText('Unhealthy')).toBeVisible();
    expect((await rowOf('codex-pool-01')).getByText('Disabled')).toBeVisible();
    expect((await rowOf('codex-pool-02')).getByText('Draining')).toBeVisible();
    expect((await rowOf('claude-pool-03')).getByText(/^Resets \d\d:\d\d$/)).toBeVisible();
  });

  it('shows holders as chips, or the slot count when the server sends none', async () => {
    await open(POOL);
    const held = await rowOf('claude-pool-02');
    expect(await held.findByText('TH-1')).toBeVisible();
  });

  it('falls back to "N of M slots in use" without holders', async () => {
    server.use(
      http.get('/api/v1/threads/pool/buckets', () =>
        HttpResponse.json([
          {
            id: 'b1',
            label: 'claude-pool-09',
            provider: 'anthropic',
            plan: 'Claude Max',
            sharing: 'pooled',
            slots: 2,
            in_use: 1,
            status: 'ok',
            version: 1,
            credential: {
              credential_type: 'claude_oauth_token',
              fingerprint: 'sha256:abcd…01',
              created_at: '2026-10-01T00:00:00.000Z',
            },
            five_hour_pct: null,
            weekly_pct: 40,
          },
        ]),
      ),
    );
    await open(POOL);
    const row = await rowOf('claude-pool-09');
    expect(row.getByText('1 of 2 slots in use')).toBeVisible();
    expect(row.getByText('In use')).toBeVisible();
  });

  it('shows a dash for the windows of an API-key account, which has none (OS5c-1)', async () => {
    await open(POOL);
    const row = await rowOf('anthropic-api-01');
    expect(row.getByText('API key')).toBeVisible();
    expect(row.getAllByText('–', { exact: true }).length).toBeGreaterThanOrEqual(2);
    expect(row.queryByText('Not reported')).toBeNull();
    expect(row.queryByRole('meter')).toBeNull();
  });

  it('shows both windows with percentages, and "Not reported" for a null', async () => {
    bucket('claude-pool-01').five_hour_pct = null;
    await open(POOL);
    const row = await rowOf('claude-pool-01');
    expect(row.getByText('Not reported')).toBeVisible();
    expect(
      row.getByRole('img', { name: 'claude-pool-01 5-hour window: not reported' }),
    ).toBeVisible();
    expect(row.getByRole('meter', { name: 'claude-pool-01 weekly limit' })).toHaveAttribute(
      'aria-valuenow',
      '64',
    );
    expect(row.getByText('64%')).toBeVisible();
  });

  it('badges a pooled login as an accepted risk', async () => {
    bucket('claude-pool-01').sharing = 'pooled';
    bucket('claude-pool-04').sharing = 'org_seat';
    await open(POOL);
    const pill = (await rowOf('claude-pool-01')).getByText('Shared login');
    expect(pill).toBeVisible();
    expect(pill.closest('[title]')).toHaveAttribute('title', 'Shared login — owner-accepted risk');
    expect((await rowOf('claude-pool-04')).queryByText('Shared login')).toBeNull();
  });

  it('has no "How accounts are shared" panel and no view-bar subtitle (D14)', async () => {
    await open(POOL);
    await table();
    expect(screen.queryByText('How accounts are shared')).toBeNull();
    expect(screen.queryByText(/Nobody owns an account/)).toBeNull();
    expect(screen.queryByText('Weekly limits reset on Mondays at 00:00 UTC.')).toBeNull();
    expect(screen.queryByText('Shared Claude and Codex accounts')).toBeNull();
    expect(screen.getByRole('heading', { name: 'Account pool' })).toBeVisible();
  });
});

describe('the thread list', () => {
  it('is never read without a project, which the server refuses with project.required', async () => {
    const unscoped: string[] = [];
    server.use(
      http.get('/api/v1/threads', ({ request }) => {
        const url = new URL(request.url);
        if (!url.searchParams.has('project')) unscoped.push(url.search);
        return HttpResponse.json({ items: [], next_cursor: null });
      }),
    );
    await open(POOL);
    await table();
    expect(unscoped).toEqual([]);
  });
});

describe('a member', () => {
  it("gets Admin's no-access state, and the old URL redirects there", async () => {
    const { router } = await open('/threads/pool', TOM);
    expect(await screen.findByRole('heading', { name: 'Admin is for admins' })).toBeVisible();
    expect(router.state.location.pathname).toBe(POOL);
    expect(screen.queryByRole('table')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Add account' })).toBeNull();
  });
});

describe('the old URL', () => {
  it('redirects /threads/pool to the Admin section, replacing the history entry', async () => {
    const { router } = await open('/threads/pool');
    await table();
    expect(router.state.location.pathname).toBe(POOL);
    expect(router.history.length).toBe(1);
  });
});

describe('an administrator', () => {
  it('has the acceptance in a menu next to Add account, not as a button of its own', async () => {
    await open(POOL);
    await screen.findByRole('button', { name: 'Add account' });
    expect(screen.queryByRole('button', { name: 'Record pooled-login acceptance' })).toBeNull();
    expect(screen.getByRole('button', { name: 'More pool actions' })).toBeVisible();
  });

  it('sees the last error under the status', async () => {
    bucket('claude-pool-01').last_error = 'Probe failed';
    bucket('claude-pool-01').status = 'unhealthy';
    await open(POOL);
    expect((await rowOf('claude-pool-01')).getByText('Probe failed')).toBeVisible();
  });

  it('adds an account', async () => {
    const user = userEvent.setup();
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Add account' }));
    const dialog = await screen.findByRole('dialog');
    await user.type(
      within(dialog).getByLabelText('Credential'),
      'sk-ant-oat01-secret alice@acme.example',
    );
    await user.click(within(dialog).getByRole('button', { name: 'Add account' }));
    const row = await rowOf('Claude Max · alice@acme.example');
    expect(row.getByText('alice@acme.example')).toBeVisible();
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('adds an OpenCode API key: the API-key provider, its credential type, hint and placeholder (OS5c-1)', async () => {
    const user = userEvent.setup();
    let sent: Record<string, unknown> = {};
    server.use(
      http.post('/api/v1/threads/pool/buckets', async ({ request }) => {
        sent = (await request.clone().json()) as Record<string, unknown>;
        return undefined;
      }),
    );
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Add account' }));
    const dialog = await screen.findByRole('dialog');
    const provider = within(dialog).getByRole('group', { name: 'Provider' });
    expect(
      within(provider)
        .getAllByRole('button')
        .map((b) => b.textContent),
    ).toEqual(['Claude', 'Codex', 'Anthropic API key', 'OpenAI API key']);
    await user.click(within(provider).getByRole('button', { name: 'OpenAI API key' }));
    const credential = within(dialog).getByLabelText('Credential');
    expect(credential).toHaveAttribute('placeholder', 'sk-proj-…');
    expect(
      within(dialog).getByText(
        /Paste an API key from the vendor’s console\. It is billed per use and used by OpenCode threads\./,
      ),
    ).toBeVisible();
    await user.type(credential, 'sk-proj-example-key-0001');
    await user.click(within(dialog).getByRole('button', { name: 'Add account' }));
    const row = await rowOf('OpenAI API key 1');
    expect(row.getByText('API key')).toBeVisible();
    expect(sent).toMatchObject({
      provider: 'openai_api',
      credential: { credential_type: 'openai_api_key', secret: 'sk-proj-example-key-0001' },
    });
  });

  it('sets the credential of an API-key account as an API key', async () => {
    const user = userEvent.setup();
    let sent: Record<string, unknown> = {};
    server.use(
      http.post('/api/v1/threads/pool/buckets/:id/credential', async ({ request }) => {
        sent = (await request.clone().json()) as Record<string, unknown>;
        return undefined;
      }),
    );
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for anthropic-api-01' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Set credential' }));
    const dialog = await screen.findByRole('dialog');
    await user.type(within(dialog).getByLabelText('API key'), 'sk-ant-api03-example-key-0002');
    await user.click(within(dialog).getByRole('button', { name: 'Save credential' }));
    await waitFor(() => {
      expect(sent).toEqual({
        credential_type: 'anthropic_api_key',
        secret: 'sk-ant-api03-example-key-0002',
      });
    });
  });

  it('says where to get a token in the Add account dialog', async () => {
    const user = userEvent.setup();
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Add account' }));
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByText(/run claude setup-token in a terminal/)).toBeVisible();
  });

  it('adds an account without a credential and sends no credential key', async () => {
    const user = userEvent.setup();
    let sent: Record<string, unknown> = {};
    server.use(
      http.post('/api/v1/threads/pool/buckets', async ({ request }) => {
        sent = (await request.clone().json()) as Record<string, unknown>;
        return undefined;
      }),
    );
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Add account' }));
    const dialog = await screen.findByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: 'Details (optional)' }));
    await user.type(within(dialog).getByLabelText('Label'), 'claude-pool-06');
    await user.click(within(dialog).getByRole('button', { name: 'Add account' }));
    const row = await rowOf('claude-pool-06');
    expect(row.getByText('No credential')).toBeVisible();
    expect(sent).not.toHaveProperty('credential');
  });

  it('keeps Label, Plan and Account email under Details (optional)', async () => {
    const user = userEvent.setup();
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Add account' }));
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).queryByLabelText('Label')).toBeNull();
    await user.click(within(dialog).getByRole('button', { name: 'Details (optional)' }));
    expect(within(dialog).getByLabelText('Label')).toBeVisible();
    expect(within(dialog).getByLabelText('Plan')).toBeVisible();
    expect(within(dialog).getByLabelText('Account email')).toBeVisible();
    expect(within(dialog).getAllByText(/Filled in from the credential/).length).toBeGreaterThan(0);
    await user.type(within(dialog).getByLabelText('Credential'), 'token');
    await user.type(within(dialog).getByLabelText('Label'), 'claude-pool-05');
    await user.type(within(dialog).getByLabelText('Plan'), 'Claude Pro');
    await user.click(within(dialog).getByRole('button', { name: 'Add account' }));
    const row = await rowOf('claude-pool-05');
    expect(row.getByText('Claude Pro')).toBeVisible();
  });

  it('shows a field error from the server', async () => {
    const user = userEvent.setup();
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Add account' }));
    const dialog = await screen.findByRole('dialog');
    await user.type(within(dialog).getByLabelText('Credential'), 'token');
    await user.click(within(dialog).getByRole('button', { name: 'Details (optional)' }));
    await user.type(within(dialog).getByLabelText('Label'), 'Bad Label');
    await user.click(within(dialog).getByRole('button', { name: 'Add account' }));
    expect(
      await within(dialog).findByText('Use 1 to 60 lowercase letters, digits and hyphens.'),
    ).toBeVisible();
    expect(within(dialog).getByLabelText('Label')).toHaveAttribute('aria-invalid', 'true');
  });

  it('sets a credential; the secret is never shown back and the field is cleared', async () => {
    const user = userEvent.setup();
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-01' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Set credential' }));
    const dialog = await screen.findByRole('dialog');
    const field = within(dialog).getByLabelText('OAuth token');
    expect(field).toHaveAttribute('type', 'password');
    await user.type(field, 'sk-secret-value');
    await user.click(within(dialog).getByRole('button', { name: 'Save credential' }));
    await waitFor(() => {
      expect(bucket('claude-pool-01').credential?.fingerprint).toBeTruthy();
    });
    expect(document.body).not.toHaveTextContent('sk-secret-value');
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
  });

  it.each([
    ['204 with no body', () => new HttpResponse(null, { status: 204 })],
    ['200 with no body', () => new HttpResponse(null, { status: 200 })],
    ['200 with the bucket', () => HttpResponse.json({ id: 'x' }, { status: 200 })],
  ] as const)('closes and refreshes the pool when the server answers %s', async (_n, answer) => {
    const user = userEvent.setup();
    let reads = 0;
    server.use(
      http.get('/api/v1/threads/pool/buckets', () => {
        reads += 1;
        return undefined;
      }),
      http.post('/api/v1/threads/pool/buckets/:id/credential', () => answer()),
    );
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-01' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Set credential' }));
    const dialog = await screen.findByRole('dialog');
    await user.type(within(dialog).getByLabelText('OAuth token'), 'sk-secret-value');
    const before = reads;
    await user.click(within(dialog).getByRole('button', { name: 'Save credential' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    await waitFor(() => {
      expect(reads).toBeGreaterThan(before);
    });
  });

  it('warns when the rotated credential belongs to another account', async () => {
    const user = userEvent.setup();
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-01' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Set credential' }));
    const dialog = await screen.findByRole('dialog');
    await user.type(within(dialog).getByLabelText('OAuth token'), 'x someone.else@acme.example');
    await user.click(within(dialog).getByRole('button', { name: 'Save credential' }));
    expect(await screen.findByText(/someone\.else@acme\.example/)).toBeVisible();
  });

  it('edits the plan and the account email', async () => {
    const user = userEvent.setup();
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-01' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Edit details' }));
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByText('Detected from the credential')).toBeVisible();
    const email = within(dialog).getByLabelText('Account email');
    await user.clear(email);
    await user.type(email, 'new.owner@acme.example');
    await user.click(within(dialog).getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(bucket('claude-pool-01').account_email).toBe('new.owner@acme.example');
    });
  });

  it('returns the plan to detection when emptied, and clears the email with null', async () => {
    const user = userEvent.setup();
    let sent: Record<string, unknown> = {};
    server.use(
      http.patch('/api/v1/threads/pool/buckets/:id', async ({ request }) => {
        sent = (await request.clone().json()) as Record<string, unknown>;
        return undefined;
      }),
    );
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-01' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Edit details' }));
    const dialog = await screen.findByRole('dialog');
    await user.clear(within(dialog).getByLabelText('Plan'));
    await user.clear(within(dialog).getByLabelText('Account email'));
    await user.click(within(dialog).getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(bucket('claude-pool-01').account_email).toBeNull();
    });
    expect(sent).toEqual({ plan: '', account_email: null });
    expect(bucket('claude-pool-01').plan_source).toBe('credential');
    expect(bucket('claude-pool-01').plan).toBe('Claude Max');
  });

  it('says the seat store is not configured on 503 and clears the secret', async () => {
    const user = userEvent.setup();
    mockThreads.seatStoreConfigured = false;
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-01' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Set credential' }));
    const dialog = await screen.findByRole('dialog');
    await user.type(within(dialog).getByLabelText('OAuth token'), 'sk-secret-value');
    await user.click(within(dialog).getByRole('button', { name: 'Save credential' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'seat store is not configured',
    );
    expect(within(dialog).getByLabelText('OAuth token')).toHaveValue('');
  });

  it('edits slots with If-Match', async () => {
    const user = userEvent.setup();
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-01' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Edit slots' }));
    const dialog = await screen.findByRole('dialog');
    const field = within(dialog).getByLabelText('Slots');
    await user.clear(field);
    await user.type(field, '3');
    await user.click(within(dialog).getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(bucket('claude-pool-01').slots).toBe(3);
    });
    expect(mockThreads.writes.at(-1)?.ifMatch).toMatch(/^"\d+"$/);
  });

  it('handles a stale version when editing slots', async () => {
    const user = userEvent.setup();
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-01' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Edit slots' }));
    const dialog = await screen.findByRole('dialog');
    bucket('claude-pool-01').version += 1;
    await user.click(within(dialog).getByRole('button', { name: 'Save' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'This account changed; try again',
    );
  });

  it('retries a stale slot edit with the refetched version and keeps the input', async () => {
    const user = userEvent.setup();
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-01' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Edit slots' }));
    const dialog = await screen.findByRole('dialog');
    const field = within(dialog).getByLabelText('Slots');
    await user.clear(field);
    await user.type(field, '3');
    const stale = bucket('claude-pool-01').version;
    bucket('claude-pool-01').version += 1;
    await user.click(within(dialog).getByRole('button', { name: 'Save' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'This account changed; try again',
    );
    expect(field).toHaveValue(3);
    await waitFor(() => {
      expect(bucket('claude-pool-01').slots).not.toBe(3);
    });
    // The refetch lands before the second try.
    await new Promise((r) => setTimeout(r, 300));
    await user.click(within(dialog).getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(bucket('claude-pool-01').slots).toBe(3);
    });
    expect(mockThreads.writes.at(-1)?.ifMatch).toBe(`"${String(stale + 1)}"`);
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
  });

  it.each([
    ['Disable', 'disabled'],
    ['Drain', 'draining'],
  ])('%s changes the status', async (item, status) => {
    const user = userEvent.setup();
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-04' }));
    await user.click(await screen.findByRole('menuitem', { name: item }));
    await waitFor(() => {
      expect(bucket('claude-pool-04').status).toBe(status);
    });
  });

  it('enables a disabled account and checks one now', async () => {
    const user = userEvent.setup();
    bucket('claude-pool-04').status = 'disabled';
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-04' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Enable' }));
    await waitFor(() => {
      expect(bucket('claude-pool-04').status).toBe('ok');
    });
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-04' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Check now' }));
    await waitFor(() => {
      expect(bucket('claude-pool-04').last_checked_at).toBeTruthy();
    });
  });

  it('records the pooled-login acceptance', async () => {
    const user = userEvent.setup();
    mockThreads.acceptances.length = 0;
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'More pool actions' }));
    await user.click(
      await screen.findByRole('menuitem', { name: 'Record pooled-login acceptance' }),
    );
    const dialog = await screen.findByRole('dialog');
    await user.type(within(dialog).getByLabelText('Note'), 'Accepted by the owner');
    await user.click(within(dialog).getByRole('button', { name: 'Record acceptance' }));
    await waitFor(() => {
      expect(mockThreads.acceptances).toHaveLength(1);
    });
  });

  it('offers the shell step-up flow when the server wants a recent sign-in', async () => {
    const user = userEvent.setup();
    mockThreads.acceptances.length = 0;
    mockState.stepUpRequired = true;
    const { router } = await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'More pool actions' }));
    await user.click(
      await screen.findByRole('menuitem', { name: 'Record pooled-login acceptance' }),
    );
    const dialog = await screen.findByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: 'Record acceptance' }));
    const prompt = await within(dialog).findByText("Confirm it's you");
    expect(prompt).toBeVisible();
    const link = within(dialog).getByRole('link', { name: 'Sign in again' });
    expect(link).toHaveAttribute(
      'href',
      `/auth/login?step_up=1&return=${encodeURIComponent(router.state.location.href)}`,
    );
    expect(mockThreads.acceptances).toHaveLength(0);
    await user.click(within(dialog).getByRole('button', { name: 'Not now' }));
    expect(within(dialog).queryByText("Confirm it's you")).toBeNull();
  });
});

const hhmm = (iso: string) => {
  const d = new Date(iso);
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
};
const asDto = (label: string) => {
  const b = bucket(label);
  return { ...b, in_use: 0, holders: [], credential: b.credential ?? null };
};

describe('Check now gives feedback (D16.1)', () => {
  const CHECKED = '2026-10-25T14:02:00.000Z';

  it('toasts the outcome of a healthy check and shows when it ran', async () => {
    const user = userEvent.setup();
    server.use(
      http.post('/api/v1/threads/pool/buckets/:id\\:check', () => {
        const b = bucket('claude-pool-01');
        b.status = 'ok';
        b.last_error = null;
        b.last_checked_at = CHECKED;
        b.version += 1;
        return HttpResponse.json(asDto('claude-pool-01'));
      }),
    );
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-01' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Check now' }));
    expect(await screen.findByText(`Checked claude-pool-01: OK at ${hhmm(CHECKED)}`)).toBeVisible();
    const row = await rowOf('claude-pool-01');
    const line = await row.findByText(`Last checked ${hhmm(CHECKED)}`);
    expect(line).toBeVisible();
    expect(line).toHaveAttribute('title');
    expect(row.queryByText(/Check failed/)).toBeNull();
  });

  it('toasts a failed check and keeps the detail inline until the next check', async () => {
    const user = userEvent.setup();
    server.use(
      http.post('/api/v1/threads/pool/buckets/:id\\:check', () => {
        const b = bucket('claude-pool-04');
        b.status = 'unhealthy';
        b.last_error = 'The provider refused the token (401).';
        b.last_checked_at = CHECKED;
        b.version += 1;
        return HttpResponse.json(asDto('claude-pool-04'));
      }),
    );
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-04' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Check now' }));
    expect(
      await screen.findByText(
        `Check failed for claude-pool-04 at ${hhmm(CHECKED)}: The provider refused the token (401).`,
      ),
    ).toBeVisible();
    const row = await rowOf('claude-pool-04');
    expect(await row.findByText('The provider refused the token (401).')).toBeVisible();
    expect(row.getByText('Unhealthy')).toBeVisible();
    expect(row.getByText(`Last checked ${hhmm(CHECKED)}`)).toBeVisible();
  });

  it('reports a failure to run the check itself', async () => {
    const user = userEvent.setup();
    mockThreads.failWrites = { status: 500, times: 1 };
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-01' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Check now' }));
    expect(await screen.findByText('Could not update claude-pool-01')).toBeVisible();
  });
});

describe('the pooled-login acceptance is asked for where it is needed (D16.3)', () => {
  const dialogTitle = 'Record pooled-login acceptance';
  const addPooled = async (user: ReturnType<typeof userEvent.setup>, label: string) => {
    await user.click(await screen.findByRole('button', { name: 'Add account' }));
    const dialog = await screen.findByRole('dialog');
    await user.type(within(dialog).getByLabelText('Credential'), 'token');
    await user.click(within(dialog).getByRole('button', { name: 'Details (optional)' }));
    await user.type(within(dialog).getByLabelText('Label'), label);
    await user.click(within(dialog).getByRole('button', { name: 'Add account' }));
  };

  it('opens the dialog at once after adding a pooled account when none is recorded', async () => {
    const user = userEvent.setup();
    mockThreads.acceptances.length = 0;
    await open(POOL);
    await addPooled(user, 'claude-pool-05');
    const dialog = await screen.findByRole('dialog', { name: dialogTitle });
    expect(
      within(dialog).getByText(
        /Pooled accounts are not used until an admin accepts shared logins \(ADR-0054\)/,
      ),
    ).toBeVisible();
    // It is the working dialog: recording closes it and the banner goes.
    await user.type(within(dialog).getByLabelText('Note'), 'Accepted by the owner');
    await user.click(within(dialog).getByRole('button', { name: 'Record acceptance' }));
    await waitFor(() => {
      expect(mockThreads.acceptances).toHaveLength(1);
    });
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(await rowOf('claude-pool-05')).toBeTruthy();
    expect(screen.queryByText(/waiting for shared-login acceptance/)).toBeNull();
  });

  it('does not open it when an acceptance exists', async () => {
    const user = userEvent.setup();
    await open(POOL);
    await addPooled(user, 'claude-pool-05');
    expect(await rowOf('claude-pool-05')).toBeTruthy();
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(screen.queryByRole('dialog', { name: dialogTitle })).toBeNull();
  });

  it('opens it after enabling a pooled account when none is recorded, and not otherwise', async () => {
    const user = userEvent.setup();
    mockThreads.acceptances.length = 0;
    bucket('claude-pool-04').status = 'disabled';
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-04' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Enable' }));
    expect(await screen.findByRole('dialog', { name: dialogTitle })).toBeVisible();
  });

  it('does not open it after enabling when an acceptance exists, or for a seat that is not pooled', async () => {
    const user = userEvent.setup();
    bucket('claude-pool-04').status = 'disabled';
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-04' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Enable' }));
    await waitFor(() => {
      expect(bucket('claude-pool-04').status).toBe('ok');
    });
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('does not open it after enabling a seat that is not pooled', async () => {
    const user = userEvent.setup();
    mockThreads.acceptances.length = 0;
    bucket('claude-pool-04').status = 'disabled';
    bucket('claude-pool-04').sharing = 'org_seat';
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-04' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Enable' }));
    await waitFor(() => {
      expect(bucket('claude-pool-04').status).toBe('ok');
    });
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('shows a banner while pooled accounts wait, and Review opens the dialog', async () => {
    const user = userEvent.setup();
    mockThreads.acceptances.length = 0;
    await open(POOL);
    const banner = await screen.findByText(
      '7 pooled accounts are waiting for shared-login acceptance',
    );
    expect(banner).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Review' }));
    expect(await screen.findByRole('dialog', { name: dialogTitle })).toBeVisible();
  });

  it('has no banner once an acceptance is recorded, or without pooled accounts', async () => {
    await open(POOL);
    await table();
    expect(screen.queryByText(/waiting for shared-login acceptance/)).toBeNull();
    expect(screen.queryByRole('button', { name: 'Review' })).toBeNull();
  });

  it('has no banner without pooled accounts', async () => {
    mockThreads.acceptances.length = 0;
    for (const b of mockThreads.buckets.values()) b.sharing = 'org_seat';
    await open(POOL);
    await table();
    expect(screen.queryByText(/waiting for shared-login acceptance/)).toBeNull();
  });

  it('opens the dialog for ?accept=1 and drops the parameter when it closes', async () => {
    const user = userEvent.setup();
    mockThreads.acceptances.length = 0;
    const { router } = await open(`${POOL}?accept=1`);
    const dialog = await screen.findByRole('dialog', { name: dialogTitle });
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(router.state.location.search).not.toHaveProperty('accept');
  });

  it('keeps the entry in the ⋯ menu', async () => {
    const user = userEvent.setup();
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'More pool actions' }));
    expect(await screen.findByRole('menuitem', { name: dialogTitle })).toBeVisible();
  });
});

describe('an unfinished account is obvious and removable (D16.4)', () => {
  it('shows "No credential" and an inline Set credential button', async () => {
    const user = userEvent.setup();
    const b = bucket('claude-pool-04');
    b.credential = null;
    b.status = 'disabled';
    await open(POOL);
    const row = await rowOf('claude-pool-04');
    expect(row.getByText('No credential')).toBeVisible();
    expect(row.queryByText('Disabled')).toBeNull();
    await user.click(row.getByRole('button', { name: 'Set credential' }));
    const dialog = await screen.findByRole('dialog');
    expect(
      within(dialog).getByRole('heading', { name: 'Set credential for claude-pool-04' }),
    ).toBeVisible();
    await user.type(within(dialog).getByLabelText('OAuth token'), 'sk-secret-value');
    await user.click(within(dialog).getByRole('button', { name: 'Save credential' }));
    await waitFor(() => {
      expect(bucket('claude-pool-04').credential?.fingerprint).toBeTruthy();
    });
  });

  it('offers no inline button for an account that has a credential', async () => {
    await open(POOL);
    const row = await rowOf('claude-pool-01');
    expect(row.queryByRole('button', { name: 'Set credential' })).toBeNull();
    expect(row.queryByText('No credential')).toBeNull();
  });

  it('removes an account after a confirmation, with If-Match', async () => {
    const user = userEvent.setup();
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-04' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Remove' }));
    const dialog = await screen.findByRole('dialog');
    expect(
      within(dialog).getByText('Remove claude-pool-04? Threads stop using it; its history stays.'),
    ).toBeVisible();
    const { id, version } = bucket('claude-pool-04');
    await user.click(within(dialog).getByRole('button', { name: 'Remove' }));
    await waitFor(() => {
      expect(mockThreads.writes.at(-1)).toMatchObject({
        method: 'DELETE',
        path: `/api/v1/threads/pool/buckets/${id}`,
        ifMatch: `"${String(version)}"`,
      });
    });
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    await waitFor(() => {
      expect(screen.queryByText('claude-pool-04')).toBeNull();
    });
  });

  it('does nothing on Cancel', async () => {
    const user = userEvent.setup();
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-04' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Remove' }));
    const dialog = await screen.findByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    expect(mockThreads.writes.filter((w) => w.method === 'DELETE')).toHaveLength(0);
    expect(await rowOf('claude-pool-04')).toBeTruthy();
  });

  it('says so when a thread still holds the account', async () => {
    const user = userEvent.setup();
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-02' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Remove' }));
    const dialog = await screen.findByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: 'Remove' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'A thread is using this account now. Drain it, and remove it when it is free.',
    );
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    expect(await rowOf('claude-pool-02')).toBeTruthy();
  });

  it('offers the shell step-up flow when the removal needs a recent sign-in', async () => {
    const user = userEvent.setup();
    mockState.stepUpRequired = true;
    await open(POOL);
    await user.click(await screen.findByRole('button', { name: 'Actions for claude-pool-04' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Remove' }));
    const dialog = await screen.findByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: 'Remove' }));
    expect(await within(dialog).findByText("Confirm it's you")).toBeVisible();
    expect(bucket('claude-pool-04')).toBeTruthy();
  });
});
