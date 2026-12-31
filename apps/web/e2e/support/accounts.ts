import { expect, type BrowserContext } from '@playwright/test';

/**
 * Creates a pooled Claude seat bucket through the admin REST route, as the signed-in context
 * (AG6b H2), and gives it a credential, which connects Claude Code (OS5b-1): an agent with no
 * account is refused at create instead of queued. The pooled seat still waits for the acceptance
 * (or a machine), so a thread stays queued or starting; the seat probe's loopback stub is not
 * served here, and a probe that cannot reach it changes no status. The mutation guard wants the
 * CSRF token of the bootstrap and the app origin.
 */
export async function createBucket(context: BrowserContext, label: string): Promise<void> {
  const base = process.env.WRAPT_E2E_BASE_URL ?? 'http://localhost:15173';
  const boot = await context.request.get('/api/v1/bootstrap', { headers: { Origin: base } });
  expect(boot.ok()).toBe(true);
  const csrf = ((await boot.json()) as { csrf_token: string }).csrf_token;
  const created = await context.request.post('/api/v1/threads/pool/buckets', {
    headers: { Origin: base, 'X-CSRF-Token': csrf, 'Idempotency-Key': `e2e-${label}` },
    data: { label, provider: 'anthropic', plan: 'Claude Max', sharing: 'pooled', slots: 2 },
  });
  expect(created.status(), await created.text()).toBe(201);
  const bucketId = ((await created.json()) as { id: string }).id;
  const credential = await context.request.post(
    `/api/v1/threads/pool/buckets/${bucketId}/credential`,
    {
      headers: { Origin: base, 'X-CSRF-Token': csrf, 'Idempotency-Key': `e2e-cred-${label}` },
      data: { credential_type: 'claude_oauth_token', secret: 'sk-ant-oat01-fictional-e2e-0002' },
    },
  );
  expect([200, 204], await credential.text()).toContain(credential.status());
}

/**
 * Connects a Claude account of the signed-in person alone, which works at once: a pooled one waits
 * for the organisation's acceptance. The seat probe asks `serveProviderStub`.
 */
export async function createSeat(context: BrowserContext, label: string): Promise<void> {
  const base = process.env.WRAPT_E2E_BASE_URL ?? 'http://localhost:15173';
  const boot = await context.request.get('/api/v1/bootstrap', { headers: { Origin: base } });
  const { csrf_token, user } = (await boot.json()) as { csrf_token: string; user: { id: string } };
  const headers = { Origin: base, 'X-CSRF-Token': csrf_token };
  const bucket = await context.request.post('/api/v1/threads/pool/buckets', {
    headers: { ...headers, 'Idempotency-Key': `e2e-${label}` },
    data: {
      label,
      provider: 'anthropic',
      plan: 'Claude Max',
      sharing: 'personal',
      holder_id: user.id,
      slots: 2,
    },
  });
  expect(bucket.status(), await bucket.text()).toBe(201);
  const bucketId = ((await bucket.json()) as { id: string }).id;
  const credential = await context.request.post(
    `/api/v1/threads/pool/buckets/${bucketId}/credential`,
    {
      headers: { ...headers, 'Idempotency-Key': `e2e-cred-${label}` },
      data: { credential_type: 'claude_oauth_token', secret: 'sk-ant-oat01-fictional-e2e-0001' },
    },
  );
  expect([200, 204], await credential.text()).toContain(credential.status());
}
