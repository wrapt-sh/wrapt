import { expect, test } from '@playwright/test';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { inProject } from './support/projects.ts';
import { MAYA_STATE } from './support/users.ts';

test.use({ storageState: MAYA_STATE });

test('create a campaign from a template, plan it, launch it with a goal and a tracked link, pause, resume, add spend, peek it and stop it with a reason', async ({
  page,
}) => {
  test.setTimeout(180_000);
  const suffix = Date.now().toString(36);
  const name = `Journey campaign ${suffix}`;

  const base = process.env.WRAPT_E2E_BASE_URL ?? 'http://localhost:15173';
  const boot = await page.context().request.get('/api/v1/bootstrap', { headers: { Origin: base } });
  expect(boot.ok()).toBe(true);
  const csrf = ((await boot.json()) as { csrf_token: string }).csrf_token;
  const post = async (path: string, data: unknown, tag: string, status: number) => {
    const response = await page.context().request.post(inProject(path), {
      headers: {
        Origin: base,
        'X-CSRF-Token': csrf,
        'Idempotency-Key': `e2e-cmp-${tag}-${suffix}`,
      },
      data,
    });
    expect(response.status(), await response.text()).toBe(status);
    return (await response.json()) as Record<string, unknown>;
  };
  // A fictional app property and a `unique` metric of persons on it: a goal needs that shape.
  const slug = `e2e-cmp-${suffix}`;
  await post(
    '/api/v1/analytics/properties',
    { slug, name: `E2E campaigns ${suffix}`, kind: 'app' },
    'property',
    201,
  );
  const metric = await post(
    '/api/v1/analytics/catalog/metrics',
    {
      spec: {
        slug: `e2e_signed_up_${suffix.replace(/[^a-z0-9]/g, '')}`,
        name: `E2E signed up ${suffix}`,
        source: 'product',
        namespace: slug,
        type: 'unique',
        unit: 'user',
        event: 'signed_up',
        grain: 'day',
      },
    },
    'metric',
    201,
  );

  // The list, the board and the shell's view tabs.
  await page.goto('/campaigns');
  await expect(page.getByRole('table', { name: 'Campaigns' })).toBeVisible();
  await expectNoSeriousA11yViolations(page);

  // Create from the first template; the template brings channels, a goal metric and tasks.
  await page.getByRole('button', { name: 'New campaign', exact: true }).first().click();
  const dialog = page.getByRole('dialog', { name: 'New campaign', exact: true });
  await expect(dialog).toBeVisible();
  await dialog.getByRole('group', { name: 'Type template' }).getByRole('button').first().click();
  await dialog.getByRole('textbox', { name: 'Name', exact: true }).fill(name);
  await dialog.getByRole('spinbutton', { name: 'Budget', exact: true }).fill('2500');
  // The default template path: the first template's metric is not measurable in the dev seed, so
  // the dialog leaves "No goal yet" with a hint and the draft is created without a goal; the goal
  // is set below on a metric of the right shape (a `unique` metric with a person unit).
  await expect(dialog.getByRole('combobox', { name: 'Goal metric', exact: true })).toHaveValue('');
  await expect(dialog.getByText(/can't be measured yet/)).toBeVisible();
  await expectNoSeriousA11yViolations(page);
  await dialog.getByRole('button', { name: 'Create draft', exact: true }).click();
  await expect(dialog).toBeHidden();

  // The new page: a draft, named, with the owner by name.
  await expect(page).toHaveURL(/\/campaigns\/MC-\d+$/);
  const key = /\/campaigns\/(MC-\d+)/.exec(page.url())?.[1] ?? '';
  expect(key).toMatch(/^MC-\d+$/);
  await expect(page.getByRole('heading', { level: 2, name, exact: true })).toBeVisible();
  await expect(page.getByText('Maya Lind').first()).toBeVisible();
  await expectNoSeriousA11yViolations(page);

  // The goal, on the metric made above.
  await post(
    `/api/v1/campaigns/${key}/goals`,
    { metric_key: metric['key'], target: 50, due_date: '2027-01-15' },
    'goal',
    200,
  );
  await page.reload();
  await expect(page.getByRole('heading', { level: 2, name, exact: true })).toBeVisible();

  // Plan: a draft becomes planned.
  const actions = page.getByRole('group', { name: 'Campaign actions', exact: true });
  const plan = actions.getByRole('button', { name: 'Plan', exact: true });
  if (await plan.isVisible()) {
    await plan.click();
    await expect(plan).toBeHidden();
  }

  // The tracked link and the starter tasks live on the work tab.
  await page.getByRole('button', { name: /^Tasks and links/ }).click();
  const link = page.getByRole('form', { name: 'New tracked link' });
  await link.getByRole('textbox', { name: 'Destination URL' }).fill('https://acme.example/pricing');
  await link.getByRole('combobox', { name: 'Source' }).fill('linkedin');
  await link.getByRole('button', { name: 'Create link', exact: true }).click();
  // The created link is in the table of the tracked links region before the journey goes on.
  const links = page.getByRole('region', { name: 'Tracked links' });
  await expect(links.getByRole('table')).toBeVisible();
  await expect(links.getByRole('row').filter({ hasText: 'linkedin / social' })).toHaveCount(1);
  await expectNoSeriousA11yViolations(page);

  // The measurement tabs open on a campaign with nothing measured yet: Leads with its model
  // switch, then the Readout tab.
  await page.getByRole('button', { name: /^Leads/ }).click();
  const models = page.getByRole('group', { name: 'Attribution model' });
  await expect(models).toBeVisible();
  await models.getByRole('button', { name: /^Influenced/ }).click();
  await expect(models.getByRole('button', { name: /^Influenced/ })).toHaveAttribute(
    'aria-pressed',
    'true',
  );
  await page.getByRole('button', { name: /^Readout/ }).click();
  await expect(page.getByText('Loading the readouts…')).toHaveCount(0);
  await expectNoSeriousA11yViolations(page);
  await page.getByRole('button', { name: 'Overview', exact: true }).click();

  // Launch: the goal and the link are there, so the guards pass.
  await actions.getByRole('button', { name: 'Launch', exact: true }).click();
  await expect(actions.getByRole('button', { name: 'Pause', exact: true })).toBeVisible();

  // Pause with a note, then resume.
  await actions.getByRole('button', { name: 'Pause', exact: true }).click();
  const pause = page.getByRole('dialog', { name: `Pause ${key}?`, exact: true });
  await pause.getByRole('textbox', { name: 'Note (optional)' }).fill('Waiting for the new page');
  await expectNoSeriousA11yViolations(page);
  await pause.getByRole('button', { name: 'Pause campaign', exact: true }).click();
  await expect(pause).toBeHidden();
  await expect(page.getByText('Waiting for the new page')).toBeVisible();
  await actions.getByRole('button', { name: 'Resume', exact: true }).click();
  await expect(actions.getByRole('button', { name: 'Pause', exact: true })).toBeVisible();

  // Add spend; the total shows, never a zero before it.
  await page.getByRole('button', { name: 'Add spend', exact: true }).click();
  const spend = page.getByRole('dialog', { name: /spend/i });
  await spend.getByRole('spinbutton', { name: 'Amount' }).fill('125');
  await spend.getByRole('button', { name: 'Add spend', exact: true }).click();
  await expect(spend).toBeHidden();
  await expect(page.getByText('$125').first()).toBeVisible();

  // The peek on the list, by key.
  await page.goto(`/campaigns?peek=${key}`);
  const peek = page.getByRole('dialog', { name, exact: true });
  await expect(peek).toBeVisible();
  await expect(peek.getByText('Maya Lind')).toBeVisible();
  await expect(peek.getByRole('link', { name: 'Open campaign' })).toBeVisible();
  await expectNoSeriousA11yViolations(page);
  await page.keyboard.press('Escape');
  await expect(peek).toBeHidden();

  // `/r/<key>` opens the page.
  await page.goto(`/r/${key}`);
  await expect(page).toHaveURL(new RegExp(`/campaigns/${key}$`));

  // Stop needs a reason.
  await page
    .getByRole('group', { name: 'Campaign actions', exact: true })
    .getByRole('button', { name: 'Stop…', exact: true })
    .click();
  const stop = page.getByRole('dialog', { name: `Stop ${key}?`, exact: true });
  await expect(stop).toBeVisible();
  await expectNoSeriousA11yViolations(page);
  await stop.getByRole('button', { name: 'Stop campaign', exact: true }).click();
  await expect(stop).toBeVisible();
  await stop.getByLabel('Reason (required)').selectOption({ label: 'Budget' });
  await stop.getByRole('button', { name: 'Stop campaign', exact: true }).click();
  await expect(stop).toBeHidden();
  await expect(page.getByText(/^Stopped /).first()).toBeVisible();
});
