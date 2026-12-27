import { expect, test } from '@playwright/test';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { inProject } from './support/projects.ts';
import { MAYA_STATE } from './support/users.ts';

test.use({ storageState: MAYA_STATE });

// The stack of `dev/e2e.sh` has no ClickHouse, so no metric has values: the journey does not read
// any. It covers what comes from Postgres alone: the annotation registry (create, table, drawer)
// and the annotation legend and numbered markers on a dashboard of one fictional metric.
test('@PA-FR-41 add a manual annotation on Changes and see it on the dashboard chart', async ({
  page,
  context,
}) => {
  test.setTimeout(120_000);
  const suffix = Date.now().toString(36);
  const slug = `e2e-app-${suffix}`;
  const base = process.env.WRAPT_E2E_BASE_URL ?? 'http://localhost:15173';

  const boot = await context.request.get('/api/v1/bootstrap', { headers: { Origin: base } });
  expect(boot.ok()).toBe(true);
  const csrf = ((await boot.json()) as { csrf_token: string }).csrf_token;
  const post = async (path: string, data: unknown, key: string, status: number) => {
    const response = await context.request.post(inProject(path), {
      headers: { Origin: base, 'X-CSRF-Token': csrf, 'Idempotency-Key': `e2e-pa-${key}-${suffix}` },
      data,
    });
    expect(response.status(), await response.text()).toBe(status);
    return (await response.json()) as Record<string, unknown>;
  };

  // A fictional app property for the namespace, a draft count metric on it, and a dashboard
  // with that metric's card.
  await post(
    '/api/v1/analytics/properties',
    { slug, name: `E2E app ${suffix}`, kind: 'app' },
    'property',
    201,
  );
  const metric = await post(
    '/api/v1/analytics/catalog/metrics',
    {
      spec: {
        slug: `e2e_opened_${suffix.replace(/[^a-z0-9]/g, '')}`,
        name: `E2E widget opened ${suffix}`,
        source: 'product',
        namespace: slug,
        type: 'count',
        unit: 'visitor',
        event: 'widget_opened',
        grain: 'day',
      },
    },
    'metric',
    201,
  );
  const dashboard = `e2e-board-${suffix}`;
  await post(
    '/api/v1/product/dashboards',
    {
      slug: dashboard,
      name: `E2E board ${suffix}`,
      namespace: slug,
      cards: [{ kind: 'metric', metric_key: metric['key'] }],
    },
    'dashboard',
    201,
  );

  // Changes: the registry starts without our namespace's rows; make one by hand.
  const label = `E2E widget release ${suffix}`;
  await page.goto(`/product/changes?dashboard=${dashboard}`);
  await expect(page.getByRole('region', { name: 'Changes' })).toBeVisible();
  await page.getByRole('button', { name: 'New annotation', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: 'New annotation', exact: true });
  await expect(dialog.getByRole('textbox', { name: 'Namespace', exact: true })).toHaveValue(slug);
  await dialog.getByRole('textbox', { name: 'Label', exact: true }).fill(label);
  await dialog.getByRole('button', { name: 'Create', exact: true }).click();
  await expect(dialog).toBeHidden();

  // The table lists it, newest first, and the row opens its drawer.
  const row = page.getByRole('row', { name: new RegExp(label) });
  await expect(row).toBeVisible();
  await expect(row).toContainText('release');
  await expect(row).toContainText(slug);
  await row.getByRole('button', { name: label, exact: true }).click();
  const drawer = page.getByRole('dialog', { name: label, exact: true });
  await expect(drawer).toBeVisible();
  await expect(drawer).toContainText(label);
  await expect(drawer.getByRole('button', { name: 'Close', exact: true })).toBeVisible();
  await drawer.getByRole('button', { name: 'Close', exact: true }).click();
  await expect(drawer).toBeHidden();
  await expectNoSeriousA11yViolations(page);

  // Metrics: the dashboard's chart shows the annotation in the legend and as marker 1. The series
  // may be empty or unavailable (no ClickHouse here); the legend and markers come from the
  // annotations query and do not wait for it.
  await page.goto(`/product?dashboard=${dashboard}`);
  await expect(page.getByRole('group', { name: 'Metrics on this dashboard' })).toBeVisible();
  const legend = page.getByRole('list', { name: 'Annotations' });
  await expect(legend).toBeVisible();
  // Other journeys may leave annotations (a launched campaign writes one), so count this one.
  await expect(legend.getByRole('listitem').filter({ hasText: label })).toHaveCount(1);
  await expect(page.getByRole('button', { name: /^Annotation \d+\b/ }).first()).toBeVisible();
  await expectNoSeriousA11yViolations(page);
});
