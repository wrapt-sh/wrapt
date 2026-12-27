import { expect, request } from '@playwright/test';

/*
 * The control plane's side of the internal sandbox API, played by a journey with the token of the
 * service account `dev/e2e.sh` made for the run (as `threads.spec.ts` does). A real control plane
 * announces its `default` runner profile before it polls (OS4b, ADR-0117 section 5); with none
 * announced no thread can start (`409 runner_unconfigured`).
 */
export async function announceDefaultRunner(): Promise<void> {
  const url = process.env.WRAPT_E2E_SANDBOX_URL;
  const token = process.env.WRAPT_E2E_SANDBOX_TOKEN;
  if (!url || !token) throw new Error('WRAPT_E2E_SANDBOX_URL and _TOKEN are set by dev/e2e.sh');
  const cp = await request.newContext({
    baseURL: url,
    extraHTTPHeaders: { Authorization: `Bearer ${token}` },
  });
  try {
    const response = await cp.post('/api/internal/sandbox/runners/default:announce', {
      data: {
        kind: 'k8s',
        capabilities: { docker_in_thread: 'unprivileged' },
        backend_identity: 'k8s:e2e/default',
      },
      headers: { 'Idempotency-Key': crypto.randomUUID() },
    });
    expect(response.status(), await response.text()).toBe(200);
  } finally {
    await cp.dispose();
  }
}
