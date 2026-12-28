import { randomUUID } from 'node:crypto';
import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { expectNoSeriousA11yViolations } from '../e2e/support/a11y.ts';
import { newProject, switchOff } from '../e2e/support/projects.ts';
import { MAYA_STATE } from '../e2e/support/users.ts';

/**
 * The setups of Web and Product analytics, each in a project nobody has worked in yet, on a server
 * that stores and collects (`dev/e2e-analytics.sh`). A setup on a server without these parts is in
 * `e2e/plugin-setup.spec.ts`.
 */
test.use({ storageState: MAYA_STATE });

const SERVER = process.env.WRAPT_E2E_API_URL ?? 'http://127.0.0.1:18083';
/** A network of the documentation, which the server's test table has in Germany. */
const VISITOR = '192.0.2.10';

const question = (page: Page, name: string) => page.getByRole('heading', { name, exact: true });
const next = (page: Page) => page.getByRole('button', { name: 'Continue', exact: true }).click();
/** What a code block says; its copy button carries the label too. */
const code = async (page: Page, label: string) =>
  (await page.getByLabel(label, { exact: true }).textContent()) ?? '';

/** A visitor of `host` opens a page and agrees in the cookie banner; the site forwards `/_hx/`. */
async function visit(request: APIRequestContext, host: string, writeKey: string, path: string) {
  const headers = { 'X-Wrapt-Site-Host': host, 'X-Wrapt-Visitor-Address': VISITOR };
  // The collector reads a new site within seconds; until then nobody has this address.
  await expect
    .poll(async () => (await request.get(`${SERVER}/_hx/s.js`, { headers })).status(), {
      timeout: 60_000,
    })
    .toBe(200);
  const now = new Date().toISOString();
  const sent = await request.post(`${SERVER}/_hx/e`, {
    headers: { ...headers, 'Content-Type': 'text/plain' },
    data: JSON.stringify({
      writeKey,
      sentAt: now,
      batch: [
        {
          type: 'page',
          messageId: randomUUID(),
          timestamp: now,
          anonymousId: randomUUID(),
          context: {
            library: { name: 'wrapt-web', version: '0.0.0' },
            consent: { analytics: 'granted' },
            page: { path, url: `https://${host}${path}`, title: 'Pricing' },
          },
        },
      ],
    }),
  });
  expect(sent.status(), await sent.text()).toBe(202);
}

test('Web analytics: from the address of a site to its first visit', async ({ page, request }) => {
  const suffix = Date.now().toString(36);
  const project = await newProject(page, `web-${suffix}`);
  const host = `shop-${suffix}.example`;

  await page.goto(`/${project}/web`);
  await expect(question(page, 'Which site?')).toBeVisible();
  await page.getByLabel('Address', { exact: true }).fill(`https://${host}/`);
  await next(page);

  // The server has a country table, so the recommended rules can be chosen.
  await expect(question(page, 'When may we measure?')).toBeVisible();
  await expect(page.getByRole('radio', { name: /^Ask first where it is required/ })).toBeChecked();
  await next(page);

  await expect(question(page, 'Connect your site')).toBeVisible();
  await expect(page.getByLabel('Forwarding rule', { exact: true })).toContainText(host);
  await expect(page.getByLabel('Tracker code', { exact: true })).toContainText('data-key="');
  const key = /data-key="([^"]+)"/.exec(await code(page, 'Tracker code'))?.[1] ?? '';
  await next(page);

  await expect(question(page, 'Connect your cookie banner')).toBeVisible();
  await expect(page.getByText('Waiting for the first visit')).toBeVisible();
  await visit(request, host, key, '/pricing');
  await expect(page.getByText('First visit received')).toBeVisible({ timeout: 30_000 });
  await expect(page.getByText(/^\/pricing · Germany · /)).toBeVisible();
  await expectNoSeriousA11yViolations(page);
  await page.getByRole('button', { name: 'Open Web analytics' }).click();

  // The report has the visit, and nobody is asked again.
  await expect(page.getByRole('heading', { level: 1, name: 'Web analytics' })).toBeVisible();
  await page.reload();
  await expect(page.getByRole('heading', { level: 1, name: 'Web analytics' })).toBeVisible();
  await expect(question(page, 'Which site?')).toBeHidden();
});

test('Product analytics without Web analytics: from the address of an app to its first event', async ({
  page,
  request,
}) => {
  const suffix = Date.now().toString(36);
  const project = await newProject(page, `product-${suffix}`);
  await switchOff(page, project, 'web');

  await page.goto(`/${project}/product`);
  await expect(question(page, 'Which app?')).toBeVisible();
  await page.getByLabel('Address', { exact: true }).fill(`app-${suffix}.example`);
  await next(page);

  await expect(question(page, 'Where do events come from?')).toBeVisible();
  await page.getByRole('radio', { name: /^Your server/ }).click();
  await next(page);

  await expect(question(page, 'Send the first event')).toBeVisible();
  await expect(page.getByText('Waiting for the first event')).toBeVisible();
  const secret = page.getByText(/^hxsk_[\w-]+$/);
  await expect(secret).toBeVisible();
  const key = (await secret.textContent()) ?? '';
  const event = {
    type: 'track',
    event: 'report_created',
    messageId: randomUUID(),
    userId: 'user-1',
    timestamp: new Date().toISOString(),
    context: { library: { name: 'analytics-node', version: '1.0.0' } },
  };
  // The collector reads a new key within seconds. A repeated event has the same id and counts once.
  await expect
    .poll(
      async () => {
        const sent = await request.post(`${SERVER}/v1/batch`, {
          headers: { Authorization: `Basic ${Buffer.from(`${key}:`).toString('base64')}` },
          data: { batch: [event], sentAt: event.timestamp },
        });
        return sent.status();
      },
      { timeout: 60_000 },
    )
    .toBe(200);
  await expect(page.getByText('First event received')).toBeVisible({ timeout: 30_000 });
  await expect(page.getByText(/^report_created · /)).toBeVisible();
  await expectNoSeriousA11yViolations(page);
  await page.getByRole('button', { name: 'Open Product analytics' }).click();

  await expect(page.getByText('There is no dashboard yet')).toBeVisible();
  await page.reload();
  await expect(page.getByText('There is no dashboard yet')).toBeVisible();
  await expect(question(page, 'Which app?')).toBeHidden();
});
