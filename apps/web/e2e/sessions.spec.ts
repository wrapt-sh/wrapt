import { expect, test } from '@playwright/test';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { MAYA_STATE } from './support/users.ts';

test.use({ storageState: MAYA_STATE });

test('@SHL-FR-84 Settings > Sessions lists this device', async ({ page }) => {
  await page.goto('/settings/sessions');

  await expect(page.getByRole('heading', { name: 'Sessions' })).toBeVisible();
  // Other journeys add sessions of their own, so only the current one is asserted.
  const table = page.getByRole('table', { name: 'Your sessions' });
  await expect(table.getByText('This device')).toHaveCount(1);
  await expect(table.getByRole('button', { name: /\(this device\)$/ })).toBeVisible();

  await expectNoSeriousA11yViolations(page);
});
