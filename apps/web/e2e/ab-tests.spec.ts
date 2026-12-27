import { expect, test, type Page, type Request } from '@playwright/test';
import { inProject } from './support/projects.ts';
import { MAYA_STATE } from './support/users.ts';

test.use({ storageState: MAYA_STATE });

// DT10b B7. The stack of `dev/e2e.sh` has no
// ClickHouse, so the journey never reads computed results: the test is created with a metric the
// owner enters by hand (manual results, ABT-FR-13), which needs only Postgres. Maya is an admin,
// so she is the reviewer too (the screens treat an admin as one until the reviewer group has its
// own list).
test('@ABT-FR-01 @ABT-FR-04 @ABT-FR-06 A/B test from a task: checklist, review, launch, stop, manual results, decision', async ({
  page,
  context,
}) => {
  test.setTimeout(180_000);
  const suffix = Date.now().toString(36);
  const base = process.env.WRAPT_E2E_BASE_URL ?? 'http://localhost:15173';
  const taskTitle = `E2E checkout test ${suffix}`;
  const property = `e2e-shop-${suffix}`;
  const propertyName = `E2E shop ${suffix}`;

  const boot = await context.request.get('/api/v1/bootstrap', { headers: { Origin: base } });
  expect(boot.ok()).toBe(true);
  const csrf = ((await boot.json()) as { csrf_token: string }).csrf_token;
  const post = async (path: string, data: unknown, key: string, status: number) => {
    const response = await context.request.post(inProject(path), {
      headers: { Origin: base, 'X-CSRF-Token': csrf, 'Idempotency-Key': `e2e-ab-${key}-${suffix}` },
      data,
    });
    expect(response.status(), await response.text()).toBe(status);
    return (await response.json()) as Record<string, unknown>;
  };

  // Seed: a task of type "A/B test", a web property and a browser SDK client for it.
  const task = await post('/api/v1/tasks', { title: taskTitle, type: 'ab' }, 'task', 201);
  const taskKey = String(task['key']);
  await post(
    '/api/v1/analytics/properties',
    {
      slug: property,
      name: propertyName,
      kind: 'web',
      timezone: 'Europe/Berlin',
      hosts: [{ host: `www.${property}.example` }],
    },
    'property',
    201,
  );
  const client = await post(
    '/api/v1/ab/sdk-clients',
    { property, environment: 'production', kind: 'browser' },
    'client',
    201,
  );
  const clientKey = String(client['client_key']);
  expect(clientKey).toMatch(/^sdk-/);

  // Create from the task, with a metric entered by hand.
  // The task page offers it (B5); the link opens the modal with the task as its origin.
  await page.goto(`/tasks/${taskKey}`);
  await page.getByRole('link', { name: 'Set up the A/B test', exact: true }).click();
  await expect(page).toHaveURL(/\/ab\?.*new=1/);
  const create = page.getByRole('dialog', { name: 'New A/B test', exact: true });
  await expect(create.getByRole('combobox', { name: 'Proposed in task', exact: true })).toHaveValue(
    taskKey,
  );
  await create.getByRole('textbox', { name: 'Name', exact: true }).fill(`Checkout copy ${suffix}`);
  await create
    .getByRole('textbox', { name: 'Hypothesis', exact: true })
    .fill('If we shorten the checkout copy then more visitors pay because there is less to read');
  await create
    .getByRole('combobox', { name: 'Primary metric', exact: true })
    .selectOption({ label: 'Other: I enter the results by hand' });
  await create.getByRole('textbox', { name: 'Metric name', exact: true }).fill('Paid visitors');
  await create.getByRole('combobox', { name: 'Property', exact: true }).selectOption(property);
  await create.getByRole('button', { name: 'Create draft', exact: true }).click();
  await expect(page).toHaveURL(/\/ab\/AB-\d+/);
  const key = /\/ab\/(AB-\d+)/.exec(page.url())?.[1] ?? '';
  expect(key).toMatch(/^AB-\d+$/);
  const detail = page.locator(`[data-ab-detail="${key}"]`);
  await expect(
    detail.getByRole('heading', { name: `Checkout copy ${suffix}`, exact: true }),
  ).toBeVisible();
  await expect(detail.getByText('Draft', { exact: true }).first()).toBeVisible();

  // A second page of the same user watches the test and is never reloaded: the status changes
  // on it through the live channel (ADR-0005).
  const watcher = await context.newPage();
  await watcher.goto(`/ab/${key}`);
  const watched = watcher.locator(`[data-ab-detail="${key}"]`);
  await expect(watched.getByText('Draft', { exact: true }).first()).toBeVisible();
  await watcher.evaluate(() => {
    document.documentElement.setAttribute('data-live-journey', 'ab-watcher');
  });

  // The checklist: each item that is not done opens its editor and gets what it asks for.
  const checklist = detail.getByRole('list', { name: 'Launch checklist' });
  await expect(checklist).toBeVisible();
  const item = (itemKey: string) => checklist.locator(`li[data-key="${itemKey}"]`);
  const openEditor = async (itemKey: string, editor: string) => {
    await item(itemKey).getByRole('button').first().click();
    const group = detail.getByRole('group', { name: `${editor} editor`, exact: true });
    await expect(group).toBeVisible();
    return group;
  };
  const save = async (group: ReturnType<Page['getByRole']>) => {
    await group.getByRole('button', { name: 'Save', exact: true }).click();
    await expect(group).toBeHidden();
  };

  // Flag: a new boolean flag the variants' values are of.
  let editor = await openEditor('flag', 'Feature flag');
  await editor
    .getByRole('combobox', { name: 'Flag', exact: true })
    .selectOption({ label: 'Create a new flag…' });
  await editor
    .getByRole('textbox', { name: 'New flag key', exact: true })
    .fill(`checkout-copy-${suffix}`);
  await save(editor);

  // Variants: A control and B, a flag value each. The values need the flag, so it is bound first
  // (the API answers `flag_required` otherwise, and binding another flag clears the values).
  editor = await openEditor('variants', 'Variants');
  await editor.getByRole('textbox', { name: 'Variant A name', exact: true }).fill('Current copy');
  await editor
    .getByRole('textbox', { name: 'Variant A description', exact: true })
    .fill('The copy as it is today');
  await editor.getByRole('textbox', { name: 'Variant A flag value', exact: true }).fill('false');
  await editor.getByRole('textbox', { name: 'Variant B name', exact: true }).fill('Short copy');
  await editor
    .getByRole('textbox', { name: 'Variant B description', exact: true })
    .fill('Half the words');
  await editor.getByRole('textbox', { name: 'Variant B flag value', exact: true }).fill('true');
  await save(editor);

  // Plan: the calculator saves the sample size and, with traffic, the end date.
  editor = await openEditor('plan', 'Plan');
  await editor.getByRole('textbox', { name: 'Baseline rate (%)', exact: true }).fill('4');
  await editor
    .getByRole('textbox', { name: 'Smallest lift to detect (%)', exact: true })
    .fill('10');
  await editor.getByRole('textbox', { name: 'Eligible units per day', exact: true }).fill('5000');
  // The QA command carries the test's version, so it must not be sent while the page still
  // refetches the test after the plan save (the server answers 412 and the mark reverts).
  const pendingAb = new Set<Request>();
  page.on('request', (r) => {
    if (r.url().includes('/api/v1/ab/')) pendingAb.add(r);
  });
  const settled = (r: Request) => pendingAb.delete(r);
  page.on('requestfinished', settled);
  page.on('requestfailed', settled);
  const planSaved = page.waitForResponse(
    (r) => r.request().method() === 'POST' && r.url().includes('/api/v1/ab:plan'),
  );
  await editor.getByRole('button', { name: 'Calculate and save plan', exact: true }).click();
  await planSaved;
  await expect(item('plan')).toHaveAttribute('data-state', 'done');
  if (await editor.isVisible())
    await editor.getByRole('button', { name: /^(Done|Cancel)$/ }).click();

  // QA: every variant is checked through its preview link.
  await expect
    .poll(async () => {
      if (pendingAb.size > 0) return false;
      await page.waitForTimeout(300);
      return pendingAb.size === 0;
    })
    .toBe(true);
  editor = await openEditor('qa', 'QA');
  for (const v of ['A', 'B']) {
    const mark = editor.getByRole('checkbox', { name: `Variant ${v} checked`, exact: true });
    // The mark is controlled: it flips when the server has saved it, so click and wait.
    await mark.click();
    await expect(mark).toHaveAttribute('aria-checked', 'true');
  }
  await expect(item('qa')).toHaveAttribute('data-state', 'done');
  await editor.getByRole('button', { name: 'Done', exact: true }).click();

  // The rest depends on the policy and on what the property already has: open what is not done.
  for (const [itemKey, name] of [
    ['overlap', 'Overlap'],
    ['aa', 'A/A test'],
  ] as const) {
    if ((await item(itemKey).count()) === 0) continue;
    if ((await item(itemKey).getAttribute('data-state')) === 'done') continue;
    editor = await openEditor(itemKey, name);
    if (itemKey === 'overlap') {
      const overlap = editor.getByRole('checkbox', { name: /^Overlap is OK/ });
      await overlap.click();
      await expect(overlap).toHaveAttribute('aria-checked', 'true');
      await save(editor);
    } else {
      await editor
        .getByRole('textbox', { name: 'Reason', exact: true })
        .fill('A new fictional property for the journey');
      await editor.getByRole('button', { name: 'Waive A/A test', exact: true }).click();
      await expect(item('aa')).toHaveAttribute('data-state', 'done');
    }
  }
  for (const state of await checklist
    .locator('li')
    .evaluateAll((lis) => lis.map((li) => li.getAttribute('data-state')))) {
    // Warnings (no guardrail) do not block; nothing may be missing.
    expect(state).not.toBe('missing');
  }

  // Submit, approve (Maya is a reviewer too), launch.
  await detail.getByRole('button', { name: 'Submit for review', exact: true }).click();
  await expect(detail.getByText('Waiting for review.')).toBeVisible();
  await expect(watched.getByText('In review', { exact: true }).first()).toBeVisible();
  await detail.getByRole('button', { name: 'Approve', exact: true }).click();
  await expect(detail.getByText('Approved.')).toBeVisible();
  await detail.getByRole('button', { name: 'Launch test', exact: true }).click();
  await expect(detail.getByText('Running', { exact: true }).first()).toBeVisible();
  // The watcher saw it without a reload.
  await expect(watched.getByText('Running', { exact: true }).first()).toBeVisible();
  await expect(watcher.locator('html')).toHaveAttribute('data-live-journey', 'ab-watcher');

  // Stop, with a reason.
  await detail.getByRole('button', { name: 'Stop…', exact: true }).click();
  const stop = page.getByRole('dialog', { name: 'Stop test', exact: true });
  await stop
    .getByRole('combobox', { name: 'Reason', exact: true })
    .selectOption({ label: 'A business decision' });
  await stop.getByRole('button', { name: 'Stop test', exact: true }).click();
  await expect(stop).toBeHidden();
  await expect(detail.getByText('Stopped', { exact: true }).first()).toBeVisible();
  await expect(watched.getByText('Stopped', { exact: true }).first()).toBeVisible();

  // Manual results: units and conversions per arm.
  await detail.getByRole('button', { name: 'Enter results', exact: true }).click();
  const manual = page.getByRole('dialog', { name: 'Enter results', exact: true });
  const fields: [string, string][] = [
    ['Units in arm A', '1000'],
    ['Conversions in arm A', '40'],
    ['Units in arm B', '1000'],
    ['Conversions in arm B', '55'],
  ];
  for (const [label, value] of fields) {
    await manual.getByRole('textbox', { name: label, exact: true }).fill(value);
  }
  await manual.getByRole('button', { name: 'Save results', exact: true }).click();
  await expect(manual.getByRole('status')).toBeVisible();
  await manual.getByRole('button', { name: 'Close', exact: true }).first().click();
  await expect(manual).toBeHidden();

  // Decide: ship B, with a reason.
  await detail.getByRole('button', { name: 'Ship variant…', exact: true }).click();
  const decide = page.getByRole('dialog', { name: 'Ship variant', exact: true });
  await decide
    .getByRole('combobox', { name: 'Variant to ship', exact: true })
    .selectOption({ index: 0 });
  await decide
    .getByRole('textbox', { name: 'Why', exact: true })
    .fill('Short copy converted better in the entered results, so we ship it.');
  // Entered results are not decision-grade by the engine's rules: the reason to decide now is
  // asked for only when the dialog shows the field.
  const now = decide.getByRole('textbox', { name: 'Why decide now', exact: true });
  // The field shows while the results load and may go once they are in (a decision-grade result
  // asks for no reason), so fill it again until it is either filled or gone.
  await expect(async () => {
    if (await now.isVisible())
      await now.fill('The numbers came from the analytics team.', { timeout: 2_000 });
  }).toPass({ timeout: 20_000 });
  await decide.getByRole('button', { name: 'Record decision', exact: true }).click();
  await expect(decide).toBeHidden();
  await expect(detail.getByText(/^Shipped/).first()).toBeVisible();
  await expect(watched.getByText(/^Shipped/).first()).toBeVisible();

  // The public flag payload (M4): fetched by the page of the app origin from the API origin, so
  // the browser applies CORS. `dev/e2e.sh` gives the API origin; the app origin is the fallback
  // (a deployment that proxies /flags).
  const api = process.env.WRAPT_E2E_API_URL ?? base;
  const result = await page.evaluate(
    async ({ url }) => {
      const response = await fetch(url, { credentials: 'omit' });
      const text = await response.text();
      return {
        status: response.status,
        cacheControl: response.headers.get('cache-control'),
        etag: response.headers.get('etag'),
        contentType: response.headers.get('content-type'),
        body: text,
      };
    },
    { url: `${api}/flags/v1/${clientKey}.json` },
  );
  expect(result.status, result.body).toBe(200);
  expect(result.contentType).toBe('application/json');
  expect(result.cacheControl).toBe(
    'public, max-age=30, stale-while-revalidate=300, stale-if-error=86400',
  );
  // ETag is readable from a cross-origin page only because of Access-Control-Expose-Headers.
  expect(result.etag).toMatch(/^"[0-9a-f]+"$/);
  const doc = JSON.parse(result.body) as { format: number; client_key: string; kind: string };
  expect(doc.format).toBe(1);
  expect(doc.client_key).toBe(clientKey);
  expect(doc.kind).toBe('browser');

  // A conditional fetch answers 304 with the same validators; an unknown client is 404.
  const conditional = await page.evaluate(
    async ({ url, etag }) => {
      const response = await fetch(url, { headers: { 'If-None-Match': etag } });
      return { status: response.status, etag: response.headers.get('etag') };
    },
    { url: `${api}/flags/v1/${clientKey}.json`, etag: result.etag ?? '' },
  );
  expect(conditional.status).toBe(304);
  expect(conditional.etag).toBe(result.etag);
  const unknown = await page.evaluate(async ({ url }) => (await fetch(url)).status, {
    url: `${api}/flags/v1/sdk-0000000000000000.json`,
  });
  expect(unknown).toBe(404);
});
