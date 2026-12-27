import { expect, test } from '@playwright/test';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { MAYA_STATE } from './support/users.ts';

test.use({ storageState: MAYA_STATE });

test('@SHL-FR-20 @SHL-FR-23 a chip opens the peek drawer, Back closes it, a peek URL opens it', async ({
  page,
}) => {
  const title = 'Build the fictional Harbor preview';
  await page.goto('/tasks');
  await expect(page).toHaveURL(
    (url) => url.pathname === '/default/tasks' && !url.search.includes('peek'),
  );

  // The task's card is a link to its page (SHL-FR-20); a plain click peeks.
  const card = page.getByRole('link', { name: title, exact: true }).first();
  await expect(card).toBeVisible();
  await card.click();
  await expect(page).toHaveURL(
    (url) => url.pathname === '/default/tasks' && url.searchParams.get('peek') === 'T-2',
  );
  const drawer = page.getByRole('dialog');
  await expect(drawer.getByRole('heading', { name: title, exact: true })).toBeVisible();

  await page.goBack();
  await expect(page).toHaveURL(
    (url) => url.pathname === '/default/tasks' && !url.searchParams.has('peek'),
  );
  await expect(page.getByRole('dialog')).toHaveCount(0);

  // A shared peek URL opens the drawer directly.
  await page.goto('/tasks?peek=T-2');
  await expect(
    page.getByRole('dialog').getByRole('heading', { name: title, exact: true }),
  ).toBeVisible();

  await expectNoSeriousA11yViolations(page);
});
