import { expect, test } from '@playwright/test';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { MAYA_STATE } from './support/users.ts';

test.use({ storageState: MAYA_STATE });

test('@CRM-FR-01 @CRM-FR-05 @CRM-FR-12 @CRM-FR-20 create a company, move it to Demo, set a next action, open it by its key, comment and find it with search', async ({
  page,
}) => {
  test.setTimeout(120_000);
  const suffix = Date.now().toString(36);
  const name = `Journey Robotics ${suffix}`;
  await page.goto('/crm');
  await expect(page.getByRole('region', { name: 'Demo', exact: true })).toBeVisible();

  await page.getByRole('button', { name: 'New company', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: 'New company', exact: true });
  await dialog.getByRole('textbox', { name: 'Company name', exact: true }).fill(name);
  await dialog
    .getByRole('textbox', { name: 'Website', exact: true })
    .fill(`journey-${suffix}.example`);
  await dialog.getByRole('button', { name: 'Add company', exact: true }).click();
  await expect(dialog).toBeHidden();

  const card = page.getByRole('group', { name, exact: true });
  await expect(card).toBeVisible();
  await expectNoSeriousA11yViolations(page);

  // The non-drag way to move a card; the drag itself is covered by the board's component tests.
  const demo = page.getByRole('region', { name: 'Demo', exact: true });
  await card.click({ button: 'right' });
  await page.getByRole('menuitem', { name: /^Stage/ }).click();
  const moved = page.waitForResponse(
    (response) =>
      response.request().method() !== 'GET' &&
      response.ok() &&
      /\/api\/v1\/deals\//.test(response.url()),
  );
  await page
    .getByRole('dialog', { name: 'Stage', exact: true })
    .getByRole('option', { name: 'Demo', exact: true })
    .click();
  await moved;
  await expect(demo.getByRole('group', { name, exact: true })).toBeVisible();

  await demo.getByRole('button', { name, exact: true }).click();
  const drawer = page.getByRole('dialog', { name, exact: true });
  await expect(drawer).toBeVisible();
  const companyKey =
    (await drawer.getByRole('link', { name: 'Open full page' }).getAttribute('href'))?.match(
      /\/crm\/companies\/(C-\d+)/,
    )?.[1] ?? '';
  expect(companyKey).toMatch(/^C-\d+$/);

  await drawer.getByRole('button', { name: /^Next action:/ }).click();
  const saved = page.waitForResponse(
    (response) =>
      response.request().method() !== 'GET' &&
      response.ok() &&
      /\/api\/v1\/deals\//.test(response.url()),
  );
  await page
    .getByRole('dialog', { name: 'Next action', exact: true })
    .getByRole('option', { name: 'Follow-up · Tomorrow', exact: true })
    .click();
  await saved;
  // The linked task shows as a chip with its key and the task's name.
  const chip = drawer.getByRole('link', { name: /^T-\d+/ }).first();
  await expect(chip).toBeVisible();
  await expect(chip).toContainText(name);
  await page.keyboard.press('Escape');

  await page.goto(`/r/${companyKey}`);
  await expect(page).toHaveURL((url) => url.pathname === `/default/crm/companies/${companyKey}`);
  await expect(page.getByRole('heading', { name, exact: true })).toBeVisible();

  await page
    .getByRole('button', { name: /^Comment/ })
    .first()
    .click();
  const composer = page
    .getByRole('group', { name: 'Comment', exact: true })
    .locator('[contenteditable="true"]');
  await expect(composer).toBeFocused();
  const text = `CRM journey note ${suffix}`;
  await composer.pressSequentially(text);
  await composer.press('ControlOrMeta+Enter');
  await expect(page.locator('article[data-comment-id]').getByText(text)).toBeVisible();
  await expectNoSeriousA11yViolations(page);

  await page.goto('/');
  await expect(page.getByRole('button', { name: /^Account menu/ })).toBeVisible();
  await page.keyboard.press('Control+K');
  const input = page.getByRole('combobox', { name: 'Search or run a command' });
  await expect(input).toBeFocused();
  await input.fill(name);
  const hit = page
    .getByRole('option', { name: new RegExp(name) })
    .filter({ hasText: companyKey })
    .first();
  await expect(hit).toBeVisible();
  await hit.click();
  await expect(page).toHaveURL(new RegExp(`/crm/companies/${companyKey}|peek=`));
});

test('@CRM-FR-34 merge a duplicate company into another from its page and open the old key', async ({
  page,
}) => {
  test.setTimeout(120_000);
  const suffix = Date.now().toString(36);
  const names = { loser: `Merge Dup ${suffix}`, survivor: `Merge Keep ${suffix}` };
  await page.goto('/crm');
  await expect(page.getByRole('region', { name: 'Inbound', exact: true })).toBeVisible();

  const keys = { loser: '', survivor: '' };
  for (const which of ['loser', 'survivor'] as const) {
    const name = names[which];
    await page.getByRole('button', { name: 'New company', exact: true }).click();
    const dialog = page.getByRole('dialog', { name: 'New company', exact: true });
    await dialog.getByRole('textbox', { name: 'Company name', exact: true }).fill(name);
    await dialog
      .getByRole('textbox', { name: 'Website', exact: true })
      .fill(`${which}-${suffix}.example`);
    await dialog.getByRole('button', { name: 'Add company', exact: true }).click();
    await expect(dialog).toBeHidden();
    await page.getByRole('button', { name, exact: true }).click();
    const drawer = page.getByRole('dialog', { name, exact: true });
    keys[which] =
      (await drawer.getByRole('link', { name: 'Open full page' }).getAttribute('href'))?.match(
        /\/crm\/companies\/(C-\d+)/,
      )?.[1] ?? '';
    expect(keys[which]).toMatch(/^C-\d+$/);
    await page.keyboard.press('Escape');
    await expect(drawer).toBeHidden();
  }

  // An admin merges the duplicate into the one to keep, from the duplicate's page.
  await page.goto(`/crm/companies/${keys.loser}`);
  await expect(page.getByRole('heading', { name: names.loser, exact: true })).toBeVisible();
  await page.getByRole('button', { name: 'Company actions', exact: true }).click();
  await page.getByRole('menuitem', { name: 'Merge into…', exact: true }).click();
  const merge = page.getByRole('dialog', { name: `Merge ${names.loser} into…`, exact: true });
  await merge.getByRole('textbox', { name: 'Find company', exact: true }).fill(names.survivor);
  await merge.getByRole('button', { name: new RegExp(names.survivor) }).click();
  const review = page.getByRole('dialog', {
    name: `Merge ${names.loser} into ${names.survivor}`,
    exact: true,
  });
  await expect(review.getByText(/What moves/)).toBeVisible();
  await review.getByRole('button', { name: 'Merge', exact: true }).click();
  // As below, the page may carry `?ctx=` (CG2's list context).
  await expect(page).toHaveURL(new RegExp(`/crm/companies/${keys.survivor}(\\?.*)?$`));
  await expect(page.getByRole('heading', { name: names.survivor, exact: true })).toBeVisible();

  // The old key opens the survivor, with a notice.
  await page.goto(`/crm/companies/${keys.loser}`);
  // The page may carry `?ctx=` (it claims the list the drawer was opened from).
  await expect(page).toHaveURL(new RegExp(`/crm/companies/${keys.survivor}(\\?.*)?$`));
  await expect(page.getByRole('heading', { name: names.survivor, exact: true })).toBeVisible();
  // The notice is the page's status line. Since DR5c part 3 an admin also sees the same words in
  // the Merges section's row (with "Undo merge"), so the locator names the notice.
  await expect(
    page.getByRole('status').filter({ hasText: `${keys.loser} was merged into this company` }),
  ).toBeVisible();
});
