import { expect, test, type Page, type Response } from '@playwright/test';
import { createSeat } from './support/accounts.ts';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import {
  announceDefaultRunner,
  controlPlane,
  event,
  post,
  serveProviderStub,
  startCommand,
} from './support/control-plane.ts';
import { submitSignInForm } from './support/sign-in.ts';
import { MAYA, MAYA_STATE } from './support/users.ts';

/*
 * A Wrapt without plugins, web app and server (`WRAPT_E2E_CORE=1 dev/e2e.sh`): signing in, a
 * thread that asks for something in the Inbox and is found by the search, a loop, and a link to a
 * plugin that is not installed. The review queue is in `review.spec.ts`, which needs no plugin.
 */
const modules = (page: Page) =>
  page.getByRole('banner').getByRole('navigation', { name: 'Modules' }).getByRole('link');

test.describe('without a session', () => {
  test.use({ storageState: { cookies: [], origins: [] } });

  test('signing in opens a Wrapt with Threads and Loops only', async ({ page }) => {
    await page.goto('/');
    await expect(page).toHaveURL(/\/(auth\/)?login/);
    await submitSignInForm(page, MAYA);
    await expect(
      page.getByRole('heading', { level: 2, name: /^Good (morning|afternoon|evening), Maya$/ }),
    ).toBeVisible();
    await expect(modules(page)).toHaveText(['Home', 'Threads', 'Loops']);
    await expectNoSeriousA11yViolations(page);
  });
});

test.describe('signed in', () => {
  test.use({ storageState: MAYA_STATE });

  test('a thread asks for approval, which is in the Inbox, and the search finds the thread', async ({
    page,
    context,
  }) => {
    test.setTimeout(120_000);
    const stamp = Date.now().toString(36);
    const goal = `Check the changelog ${stamp}`;
    await announceDefaultRunner();
    const cp = await controlPlane();
    const probe = await serveProviderStub();
    try {
      await createSeat(context, `e2e-core-${stamp}`);
      await page.goto('/threads');
      const box = page.getByRole('textbox', { name: 'Message for a new thread' });
      await box.fill(goal);
      await box.press('Enter');
      await expect(page).toHaveURL((url) => /^\/default\/threads\/TH-\d+$/.test(url.pathname));
      const key = new URL(page.url()).pathname.split('/').pop() ?? '';

      // The machine comes up and the agent asks before it runs a command.
      const { sandbox, generation } = await startCommand(cp, key);
      const report = (transition: string, attempt: number, state: string, extra = {}) =>
        post(cp, `/sandbox/${sandbox}/state`, { generation, transition, attempt, state, ...extra });
      const machine = { id: `vm-${stamp}`, image: 'wrapt-thread:stable', zone: 'zone-a' };
      await report('claim', 1, 'claiming');
      await report('attach', 1, 'attaching', { workspace_ref: `vol-${stamp}` });
      await report('attach', 1, 'booting', { machine });
      await report('attach', 2, 'ready', { machine });
      const asked = {
        approval_id: crypto.randomUUID(),
        kind: 'tool',
        details: { tool: 'bash', input: { command: 'git push' } },
      };
      await post(cp, `/sandbox/${sandbox}/events`, {
        generation,
        events: [event('turn.started', {}), event('approval.requested', asked)],
      });

      // Home and the Inbox say so, and the item opens the thread.
      await page.goto('/');
      const needs = page.getByRole('button', { name: /^Needs you/ });
      await needs.click();
      const list = page.getByRole('region', { name: 'Needs you' });
      await expect(list.getByText(key).first()).toBeVisible();
      await page.goto('/inbox');
      const row = page
        .getByRole('grid', { name: 'Inbox items' })
        .getByRole('row')
        .filter({ hasText: key });
      await expect(row).toBeVisible();
      await expectNoSeriousA11yViolations(page);
      await expect(row.getByRole('link', { name: key })).toHaveAttribute('href', `/r/${key}`);
      await page.goto(`/r/${key}`);
      await expect(page).toHaveURL((url) => url.pathname.endsWith(`/threads/${key}`));
      await expect(page.getByRole('button', { name: 'Allow once' })).toBeVisible();

      // The search finds it by a word of its title.
      await page.goto('/loops');
      await page.getByRole('banner').getByRole('button', { name: 'Search' }).click();
      await page
        .getByRole('combobox', { name: 'Search or run a command' })
        .fill(`changelog ${stamp}`);
      await page
        .getByRole('option', { name: new RegExp(goal) })
        .first()
        .click();
      await expect(page).toHaveURL((url) => url.pathname.endsWith(`/threads/${key}`));
    } finally {
      await cp.dispose();
      probe.close();
    }
  });

  test('a loop is created and opened', async ({ page }) => {
    const name = `Look for library updates ${Date.now().toString(36)}`;
    await page.goto('/loops');
    await page.getByRole('button', { name: 'New loop', exact: true }).click();
    const dialog = page.getByRole('dialog', { name: 'New loop' });
    await expect(dialog.getByText(/\b(tasks?|notes?)\b/i)).toHaveCount(0);
    await dialog.getByRole('textbox', { name: 'Name', exact: true }).fill(name);
    await dialog
      .getByRole('textbox', { name: 'Instructions' })
      .fill('List the libraries that have a newer version.');
    await expectNoSeriousA11yViolations(page);
    const answered = page.waitForResponse(
      (r: Response) =>
        r.request().method() === 'POST' && new URL(r.url()).pathname === '/api/v1/loops',
    );
    await dialog.getByRole('button', { name: 'Create loop' }).click();
    const response = await answered;
    expect(response.status(), await response.text()).toBe(201);
    const key = ((await response.json()) as { loop: { key: string } }).loop.key;
    await expect(page).toHaveURL((url) => url.pathname === `/default/loops/${key}`);
    await expect(page.getByRole('heading', { level: 2, name })).toBeVisible();
  });

  test('a link to a plugin that is not installed says so and leads to Plugins', async ({
    page,
  }) => {
    for (const path of ['/tasks', '/r/T-12']) {
      await page.goto(path);
      await expect(page.getByRole('heading', { name: 'Tasks is not installed' })).toBeVisible();
    }
    await expectNoSeriousA11yViolations(page);
    await page.getByRole('button', { name: 'Open Plugins' }).click();
    await expect(page).toHaveURL((url) => url.pathname === '/admin/plugins');
    await expect(page.getByRole('heading', { name: 'Plugins', exact: true })).toBeVisible();
  });
});
