import { expect, test, type Page } from '@playwright/test';
import { createBucket } from './support/accounts.ts';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { serveScriptedProvider } from './support/ai.ts';
import { announceDefaultRunner } from './support/control-plane.ts';
import { MAYA_STATE } from './support/users.ts';

/*
 * Home as the Launchpad (HL3 and HL6; PRD-00
 * SHL-FR-140, -141, -142, -144): Home loads with the greeting, the box (Ask by default) and Needs
 * you; a thread started from the box opens on its page with the pills as its task and context
 * (plan E3, E16); and a question asked in the box is answered by the server's real Ask loop, whose
 * `ai` double (`support/ai.ts`) makes one read tool call through the real gateway, and the answer
 * cites the entity that call returned (plan HL6, ADR-0129).
 */
test.use({ storageState: MAYA_STATE });

// A thread starts only once a runner is announced (`409 runner_unconfigured` otherwise), and only
// with a connected account for its agent (OS5b-1: `422 not_connected` otherwise).
test.beforeAll(async ({ browser }) => {
  await announceDefaultRunner();
  const maya = await browser.newContext({ storageState: MAYA_STATE });
  try {
    await createBucket(maya, 'e2e-home-claude');
  } finally {
    await maya.close();
  }
});

/** Brings `ref` into the box with *+ Context*, searching for `query`. */
async function addContext(page: Page, query: string, ref: string) {
  const box = page.getByRole('region', { name: 'Start a thread' });
  await box.getByRole('button', { name: 'Context' }).click();
  const dialog = page.getByRole('dialog', { name: 'Add context' });
  await dialog.getByRole('textbox', { name: 'Search for context' }).fill(query);
  await dialog
    .getByRole('button', { name: new RegExp(`^${ref}\\b`) })
    .first()
    .click();
  await expect(dialog).toHaveCount(0);
  await expect(box.getByRole('button', { name: `Remove ${ref}` })).toBeVisible();
}

test('@SHL-FR-140 @SHL-FR-144 Home loads with the greeting, the box and Needs you', async ({
  page,
}) => {
  await page.goto('/');
  await expect(page).toHaveURL((url) => url.pathname === '/default');
  await expect(
    page.getByRole('heading', { level: 2, name: /^Good (morning|afternoon|evening), Maya$/ }),
  ).toBeVisible();
  await expect(page.getByText('Ask, start work, or pick up where you left off')).toBeVisible();
  // Focus (2026-12-19): the lists stand behind their words at the bottom, closed on arrival.
  const needs = page.getByRole('button', { name: /^Needs you/ });
  await expect(needs).toHaveAttribute('aria-expanded', 'false');
  await needs.click();
  await expect(page.getByRole('region', { name: 'Needs you' })).toBeVisible();
  await needs.click();
  // Ask is offered (a provider key is configured for the run), so it is the default mode.
  const box = page.getByRole('region', { name: 'Ask' });
  await expect(box.getByRole('textbox', { name: 'Ask a question' })).toBeVisible();
  await expect(
    box.getByRole('group', { name: 'Mode' }).getByRole('button', { name: 'Start a thread' }),
  ).toBeVisible();
  // Home no longer has the company feed or the module panels (D1).
  await expect(page.getByText('Across the company')).toHaveCount(0);
  await expectNoSeriousA11yViolations(page);
});

test('@SHL-FR-141 a thread started from Home opens on its page with its context listed', async ({
  page,
}) => {
  await page.goto('/');
  await page
    .getByRole('group', { name: 'Mode' })
    .getByRole('button', { name: 'Start a thread' })
    .click();
  const box = page.getByRole('region', { name: 'Start a thread' });
  const input = box.getByRole('textbox', { name: 'Describe the work' });
  await expect(input).toBeVisible();
  await input.fill('Compare the Harbor preview with its checklist');
  await addContext(page, 'Harbor checklist', 'T-3');
  await addContext(page, 'Harbor preview', 'T-2');

  const created = page.waitForResponse(
    (r) => r.request().method() === 'POST' && new URL(r.url()).pathname === '/api/v1/threads',
  );
  await box.getByRole('button', { name: 'Send' }).click();
  const response = await created;
  expect(response.status(), await response.text()).toBe(201);
  // Home sends the message, the first task as `task`, the other pills as `context`, and only what
  // it shows (plan E16): no start branch, Plan first or skills.
  const body = response.request().postDataJSON() as Record<string, unknown>;
  expect(body).toMatchObject({
    message: 'Compare the Harbor preview with its checklist',
    task: 'T-3',
    context: ['T-2'],
    project: 'default',
  });
  for (const hidden of ['base_branch', 'plan_first', 'skills', 'image_channel', 'keep_awake_hours'])
    expect(body).not.toHaveProperty(hidden);

  await expect(page).toHaveURL((url) => /^\/default\/threads\/TH-\d+$/.test(url.pathname));
  await page.getByRole('button', { name: 'Thread actions' }).click();
  await page.getByRole('menuitem', { name: 'Info' }).click();
  const info = page.getByRole('complementary', { name: 'Thread info' });
  await expect(info).toBeVisible();
  const context = info.locator('section', {
    has: page.getByRole('heading', { name: 'Context', exact: true }),
  });
  await expect(context.getByText('T-2').first()).toBeVisible();
  await expectNoSeriousA11yViolations(page);
});

test('@SHL-FR-142 a question asked on Home is answered from a real read tool call and cites it', async ({
  page,
}) => {
  test.setTimeout(90_000);
  const provider = await serveScriptedProvider(
    'T-3',
    (ref) => `The checklist you asked about is tracked in [[${ref}]].`,
  );
  try {
    await page.goto('/');
    const box = page.getByRole('region', { name: 'Ask' });
    const input = box.getByRole('textbox', { name: 'Ask a question' });
    await expect(input).toBeVisible();
    await input.fill('Where is the Harbor checklist tracked?');
    const created = page.waitForResponse(
      (r) => r.request().method() === 'POST' && new URL(r.url()).pathname === '/api/v1/asks',
    );
    await box.getByRole('button', { name: 'Send' }).click();
    const response = await created;
    expect(response.status(), await response.text()).toBe(202);
    expect(response.request().postDataJSON()).toEqual({
      question: 'Where is the Harbor checklist tracked?',
      project: 'default',
    });
    const { id } = (await response.json()) as { id: string };

    // The answer arrives through the kind-only notices; the citation is a chip, also in Sources.
    const answer = page.getByRole('region', { name: 'Answer' });
    await expect(answer.getByText(/is tracked in/)).toBeVisible({ timeout: 60_000 });
    await expect(answer.locator('[data-ref="T-3"]')).toHaveCount(2);
    await expect(answer.getByText('Sources')).toBeVisible();
    await expect(answer.getByText(/^Claude Opus 5\.5 · shell\.ask v1 · \d\d:\d\d$/)).toBeVisible();
    await expect(answer.getByRole('button', { name: 'Continue in a thread' })).toBeVisible();
    await expect(input).toHaveAttribute('placeholder', 'Ask a follow-up');

    // The double saw the real loop: read tools only, then the gateway's result for T-3.
    expect(provider.requests).toHaveLength(2);
    const offered = (provider.requests[0]?.tools ?? []).map((t) => t.name);
    expect(offered).toContain('wrapt_get');
    for (const outside of ['tasks_create', 'internet_fetch', 'internet_search', 'comments_create'])
      expect(offered).not.toContain(outside);
    const result = (provider.requests[1]?.messages ?? [])
      .flatMap((m) => (Array.isArray(m.content) ? m.content : []))
      .find((b) => b.type === 'tool_result');
    expect(result?.is_error ?? false).toBe(false);
    expect(JSON.stringify(result?.content)).toContain('T-3');

    // The server recorded the step and kept the verified citation.
    const stored = await page.request.get(`/api/v1/asks/${id}`);
    expect(stored.status()).toBe(200);
    const turn = ((await stored.json()) as { turns: Record<string, unknown>[] }).turns[0];
    expect(turn).toMatchObject({ state: 'answered', citations: ['T-3'] });
    expect(turn?.steps).toEqual([expect.objectContaining({ tool: 'wrapt.get', state: 'done' })]);
    await expectNoSeriousA11yViolations(page);
  } finally {
    await provider.close();
  }
});
