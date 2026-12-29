import { expect, test, type Page } from '@playwright/test';
import { signInAs } from './mock-sign-in.ts';

/*
 * The panel of a person and of an organization (ADR-0126 section 9) while the CRM is off: as an
 * administrator, as a member without the revenue and analytics classes, and the merge dialog.
 */

async function panelOf(page: Page, person: string, ref: string, name: string) {
  await page.goto(`/?peek=${ref}`);
  await signInAs(page, person);
  const panel = page.getByRole('dialog', { name, exact: true });
  await expect(panel.getByRole('region', { name: 'Identifiers' })).toBeVisible();
  await expect(panel.getByRole('status', { name: /^Loading/ })).toHaveCount(0);
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await page.mouse.move(0, 0);
  return panel;
}

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test.beforeEach(async ({ page }) => {
      await page.clock.setFixedTime(new Date('2026-12-09T10:00:00+01:00'));
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
        localStorage.setItem('wrapt.mock.plugins', 'crm-off');
      }, theme);
    });

    test('person', async ({ page }) => {
      const panel = await panelOf(page, 'Maya Lind', 'P-214', 'Maya Okafor');
      await expect(panel).toHaveScreenshot(`person-${theme}.png`);
    });

    test('person, as a member', async ({ page }) => {
      const panel = await panelOf(page, 'Tom Becker', 'P-214', 'Maya Okafor');
      await expect(panel).toHaveScreenshot(`person-member-${theme}.png`);
    });

    test('organization', async ({ page }) => {
      const panel = await panelOf(page, 'Maya Lind', 'C-12', 'Northwind Trading');
      await expect(panel).toHaveScreenshot(`organization-${theme}.png`);
    });

    test('merge dialog', async ({ page }) => {
      const panel = await panelOf(page, 'Maya Lind', 'P-214', 'Maya Okafor');
      await panel.getByRole('button', { name: 'Review merge with P-301', exact: true }).click();
      const dialog = page.getByRole('dialog', { name: /^Merge / });
      await expect(dialog.getByRole('radiogroup').first()).toBeVisible();
      await page.mouse.move(0, 0);
      await expect(dialog).toHaveScreenshot(`merge-dialog-${theme}.png`);
    });
  });
}
