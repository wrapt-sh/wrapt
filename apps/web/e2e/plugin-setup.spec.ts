import { expect, test } from '@playwright/test';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { MAYA_STATE } from './support/users.ts';

test.use({ storageState: MAYA_STATE });

/** The setups on first launch (PRD-15 section 5.5), each in a project nobody has worked in yet. */

test('the CRM of a new project asks where deal values come from, once', async ({ page }) => {
  test.setTimeout(120_000);
  const suffix = Date.now().toString(36);
  const slug = `setup-${suffix}`;
  const base = process.env.WRAPT_E2E_BASE_URL ?? 'http://localhost:15173';
  const boot = await page.request.get('/api/v1/bootstrap', { headers: { Origin: base } });
  const { csrf_token } = (await boot.json()) as { csrf_token: string };
  const created = await page.request.post('/api/v1/projects', {
    headers: { Origin: base, 'X-CSRF-Token': csrf_token, 'Idempotency-Key': `e2e-${slug}` },
    data: { slug, name: `Setup ${suffix}` },
  });
  expect(created.status(), await created.text()).toBe(201);

  // The seeded project is in use: nobody is asked there.
  await page.goto('/default/crm');
  await expect(page.getByRole('region', { name: 'Demo', exact: true })).toBeVisible();

  const question = page.getByRole('heading', { name: 'Where do deal values come from?' });
  await page.goto(`/${slug}/crm`);
  await expect(question).toBeVisible();
  await expectNoSeriousA11yViolations(page);

  // The journeys' server has no analytics, so typed values are the only choice.
  await expect(page.getByRole('radio', { name: /^Stripe prices/ })).toBeDisabled();
  await expect(page.getByRole('radio', { name: /^Typed on each deal/ })).toBeChecked();
  await page.getByRole('button', { name: 'Continue' }).click();
  await expect(page.getByRole('heading', { name: 'The CRM is ready' })).toBeVisible();
  await page.getByRole('button', { name: 'Add a company' }).click();

  const dialog = page.getByRole('dialog', { name: 'New company', exact: true });
  const company = `First ${suffix}`;
  await dialog.getByRole('textbox', { name: 'Company name', exact: true }).fill(company);
  await dialog.getByRole('button', { name: 'Add company', exact: true }).click();
  await expect(dialog).toBeHidden();
  await expect(page.getByRole('group', { name: company, exact: true })).toBeVisible();

  // It does not come back, and the settings open it again.
  await page.reload();
  await expect(page.getByRole('group', { name: company, exact: true })).toBeVisible();
  await expect(question).toBeHidden();
  await page.goto(`/${slug}/crm?setup=1`);
  await expect(question).toBeVisible();
  await page.getByRole('button', { name: 'Close' }).click();
  await expect(page.getByRole('group', { name: company, exact: true })).toBeVisible();
});
