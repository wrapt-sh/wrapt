import { expect, test } from '@playwright/test';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { inProject } from './support/projects.ts';
import { MAYA_STATE } from './support/users.ts';

test.use({ storageState: MAYA_STATE });

test('@WEB-FR-31 create a virtual event and a goal on it, and see both in the Events tab', async ({
  page,
  context,
}) => {
  test.setTimeout(120_000);
  const suffix = Date.now().toString(36);
  const slug = `e2e-site-${suffix}`;
  const base = process.env.WRAPT_E2E_BASE_URL ?? 'http://localhost:15173';

  // The e2e database has no web property: create a fictional one through the admin REST route,
  // as the signed-in admin (the mutation guard wants the CSRF token and the app origin).
  const boot = await context.request.get('/api/v1/bootstrap', { headers: { Origin: base } });
  expect(boot.ok()).toBe(true);
  const csrf = ((await boot.json()) as { csrf_token: string }).csrf_token;
  const created = await context.request.post(inProject('/api/v1/analytics/properties'), {
    headers: { Origin: base, 'X-CSRF-Token': csrf, 'Idempotency-Key': `e2e-web-${suffix}` },
    data: {
      slug,
      name: `E2E site ${suffix}`,
      kind: 'web',
      hosts: [{ host: `${suffix}.e2e.example`, environment: 'production' }],
    },
  });
  expect(created.status(), await created.text()).toBe(201);

  await page.goto(`/web?tab=events&property=${slug}`);
  await expect(page.getByRole('heading', { name: 'Web analytics', exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: 'New event', exact: true })).toBeVisible();

  // The virtual event: a click on [data-track=billing-toggle] on /pricing.
  await page.getByRole('button', { name: 'New event', exact: true }).click();
  const eventDialog = page.getByRole('dialog', { name: 'New event', exact: true });
  await eventDialog
    .getByRole('textbox', { name: 'Name', exact: true })
    .fill('Pricing billing toggle');
  await expect(eventDialog.getByRole('textbox', { name: 'Slug', exact: true })).toHaveValue(
    'pricing_billing_toggle',
  );
  await eventDialog.getByRole('textbox', { name: 'Rule 1 value' }).fill('billing-toggle');
  await eventDialog.getByRole('button', { name: 'Add rule', exact: true }).click();
  await eventDialog.getByRole('combobox', { name: 'Rule 2 field' }).click();
  await page.getByRole('option', { name: 'Page path', exact: true }).click();
  await eventDialog.getByRole('textbox', { name: 'Rule 2 value' }).fill('/pricing');
  await eventDialog.getByRole('button', { name: 'Create event', exact: true }).click();
  await expect(eventDialog).toBeHidden();

  const eventRow = page.getByRole('row', { name: /pricing_billing_toggle/ });
  await expect(eventRow).toBeVisible();
  await expect(eventRow).toContainText('Click on [data-track=billing-toggle] on /pricing');

  // The goal on it.
  await page.getByRole('button', { name: 'New goal', exact: true }).click();
  const goalDialog = page.getByRole('dialog', { name: 'New goal', exact: true });
  await goalDialog
    .getByRole('textbox', { name: 'Name', exact: true })
    .fill('Looked at billing options');
  await goalDialog.getByRole('button', { name: 'Virtual event', exact: true }).click();
  await goalDialog.getByRole('combobox', { name: 'Virtual event', exact: true }).click();
  await page.getByRole('option', { name: /Pricing billing toggle/ }).click();
  await goalDialog.getByRole('button', { name: 'Create goal', exact: true }).click();
  await expect(goalDialog).toBeHidden();

  await expect(page.getByText('Looked at billing options', { exact: true })).toBeVisible();
  await expect(page.getByText('Virtual event Pricing billing toggle')).toBeVisible();
  await expectNoSeriousA11yViolations(page);
});

test('@WEB-FR-31 the Overview of a property without data keeps the empty state and the range control', async ({
  page,
  context,
}) => {
  const suffix = Date.now().toString(36);
  const slug = `e2e-empty-${suffix}`;
  const base = process.env.WRAPT_E2E_BASE_URL ?? 'http://localhost:15173';
  const boot = await context.request.get('/api/v1/bootstrap', { headers: { Origin: base } });
  expect(boot.ok()).toBe(true);
  const csrf = ((await boot.json()) as { csrf_token: string }).csrf_token;
  const created = await context.request.post(inProject('/api/v1/analytics/properties'), {
    headers: { Origin: base, 'X-CSRF-Token': csrf, 'Idempotency-Key': `e2e-web-empty-${suffix}` },
    data: {
      slug,
      name: `E2E empty ${suffix}`,
      kind: 'web',
      hosts: [{ host: `${suffix}.empty.e2e.example`, environment: 'production' }],
    },
  });
  expect(created.status(), await created.text()).toBe(201);

  // No pageviews, sessions or signups yet: `has_data` is false, so the Tracker and Consent panels
  // stay (PRD-06 section 6) and no tile, chart or table is drawn.
  await page.goto(`/web?property=${slug}&range=7`);
  await expect(page.getByRole('region', { name: 'Tracker', exact: true })).toBeVisible();
  await expect(page.getByRole('region', { name: 'Consent', exact: true })).toBeVisible();
  await expect(page.getByRole('group', { name: 'Visitors', exact: true })).toHaveCount(0);
  const range = page.getByRole('group', { name: 'Date range' });
  await expect(range.getByRole('button', { name: '7 days' })).toHaveAttribute(
    'aria-pressed',
    'true',
  );
  await expect(range.getByRole('button', { name: 'Custom' })).toBeVisible();
  await expectNoSeriousA11yViolations(page);
});
