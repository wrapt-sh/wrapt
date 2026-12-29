import { execFileSync } from 'node:child_process';
import { expect, test, type Page } from '@playwright/test';
import { expectNoSeriousA11yViolations } from '../e2e/support/a11y.ts';
import { inProject, write } from '../e2e/support/projects.ts';
import { MAYA, MAYA_STATE, TOM_STATE } from '../e2e/support/users.ts';
import { track } from './tracker.ts';

/**
 * A person known to Web Analytics only, while the CRM is off (ADR-0126 section 9): a form on a site
 * creates the person, the shell's panel opens them, and the CRM's own screen does once the CRM is
 * back and has the record.
 */
test.use({ storageState: MAYA_STATE });

/** One value from the run's own database (`dev/e2e-analytics.sh` makes and drops it). */
function sql(statement: string): string {
  const url = process.env.WRAPT_E2E_DB_URL;
  if (url === undefined) throw new Error('WRAPT_E2E_DB_URL is not set');
  return execFileSync('psql', [url, '-qtAX', '-v', 'ON_ERROR_STOP=1', '-c', statement], {
    encoding: 'utf8',
  }).trim();
}

/** Lets the scheduler run these jobs now; on a real server their minute or their night comes. */
const due = (...jobs: string[]): string =>
  sql(
    `UPDATE jobs.schedule SET next_run_at = now() WHERE name IN (${jobs.map((j) => `'${j}'`).join(', ')})`,
  );

/** The Directory answers once it has the CRM's records and a full comparison found no difference. */
async function directoryServes(): Promise<void> {
  const state = (what: string) => () =>
    sql(`SELECT count(*) FROM directory.sync_state WHERE ${what}`);
  due('crm.directory_backfill');
  await expect
    .poll(state('backfill_completed_at IS NOT NULL AND rules_copied_at IS NOT NULL'), {
      timeout: 60_000,
    })
    .toBe('1');
  due('directory.drift_check.full');
  await expect
    .poll(state('last_drift_full_at IS NOT NULL AND last_drift_count = 0'), { timeout: 60_000 })
    .toBe('1');
}

/** The key search gives the person, or '' while nobody of that name is there. */
async function keyOf(page: Page, name: string): Promise<string> {
  const found = await page.request.get(
    `/api/v1/search?kinds=person&project=all&q=${encodeURIComponent(name)}`,
  );
  if (!found.ok()) return '';
  const { groups } = (await found.json()) as {
    groups: { items: { ref: string; title: string }[] }[];
  };
  return groups.flatMap((g) => g.items).find((i) => i.title === name)?.ref ?? '';
}

test('a person known to Web analytics only, while the CRM is off', async ({
  page,
  browser,
  request,
}) => {
  test.setTimeout(240_000);
  const suffix = Date.now().toString(36);
  const name = `Lena ${suffix.charAt(0).toUpperCase()}${suffix.slice(1)}`;
  const email = `lena-${suffix}@reader-${suffix}.example`;
  const host = `site-${suffix}.example`;

  // Administrators, too, read a contact only with the data class of what is known: here, a form.
  await write(page, '/admin/grants', `pii-${suffix}`, {
    user_id: MAYA.id,
    data_class: 'crm.pii',
    reason: 'journey',
  });
  await directoryServes();
  const site = await write(page, inProject('/analytics/properties'), `site-${suffix}`, {
    slug: `site-${suffix}`,
    name: 'Harbor Books',
    kind: 'web',
    hosts: [{ host }],
  });
  const { property } = (await site.json()) as { property: { browser_keys: { key: string }[] } };
  await write(page, '/plugins/crm:disable', `crm-off-${suffix}`);

  // Somebody fills in the form the tracker watches. Web hands a form over once the site's visits
  // are counted past it, which takes a later visit.
  const writeKey = property.browser_keys[0]?.key ?? '';
  await track(request, host, writeKey, '/demo', {
    type: 'identify',
    traits: { email, name, $hx_form: 'demo' },
  });
  await expect
    .poll(
      async () => {
        await track(request, host, writeKey, '/pricing');
        due('analytics.identity', 'analytics.sessions', 'web.identification_handoff');
        return keyOf(page, name);
      },
      { timeout: 90_000, intervals: [2_000] },
    )
    .toMatch(/^P-\d+$/);
  const key = await keyOf(page, name);

  // ⌘K finds the person as a plain row, and the panel opens.
  await page.goto('/');
  await page.getByRole('button', { name: 'Search', exact: true }).click();
  await page.getByRole('combobox', { name: 'Search or run a command' }).fill(name);
  await page
    .getByRole('group', { name: 'People' })
    .getByRole('option', { name: new RegExp(name) })
    .click();
  const panel = page.getByRole('dialog', { name });
  await expect(panel.getByText('Known to Web Analytics')).toBeVisible();
  await expect(panel.getByRole('region', { name: 'Identifiers' })).toContainText(email);
  await expect(page).toHaveURL(new RegExp(`peek=${key}`));
  await expectNoSeriousA11yViolations(page);
  await page.reload();
  await expect(panel.getByText('Known to Web Analytics')).toBeVisible();

  // The address of the person opens the same panel, also when it is loaded again.
  await page.goto(`/r/${key}`);
  await expect(panel.getByText('Known to Web Analytics')).toBeVisible();
  await page.reload();
  await expect(panel.getByText('Known to Web Analytics')).toBeVisible();

  // A member without the data class learns that the person exists, not who it is.
  const tom = await browser.newContext({ storageState: TOM_STATE });
  try {
    const his = await tom.newPage();
    await his.goto(`/r/${key}`);
    await expect(his.getByText(`${key} · no access`)).toBeVisible();
    await expect(his.getByText(name)).toHaveCount(0);
    expect(await keyOf(his, name)).toBe('');
  } finally {
    await tom.close();
  }

  // The CRM is back. Until it has the record the panel stays; then the CRM opens the person.
  await write(page, '/plugins/crm:enable', `crm-on-${suffix}`);
  await expect
    .poll(
      async () => {
        due('crm.directory_adopt_reconcile');
        return (await page.request.get(`/api/v1/people/${key}`)).status();
      },
      { timeout: 60_000, intervals: [2_000] },
    )
    .toBe(200);
  await page.goto(`/?peek=${key}`);
  await expect(
    page.getByRole('dialog').getByRole('region', { name: `Person ${name}` }),
  ).toBeVisible();
  await expect(page.getByText('Known to Web Analytics')).toHaveCount(0);
  await page.goto(`/r/${key}`);
  await expect(page).toHaveURL(new RegExp(`/crm/people/${key}`));
});
