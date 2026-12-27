import { mkdirSync } from 'node:fs';
import { resolve } from 'node:path';
import { expect, test } from '@playwright/test';
import { signInAs } from './mock-sign-in.ts';

/*
 * The Companies tab and its drawer on the mock build (DT5c task 18). The journey checks run on
 * every pass; the captures (1440x900, light and dark) are written only when `WRAPT_SCREENS_DIR`
 * names a directory, so no baselines are kept. Fictional data only (the mock's `.example` domains).
 */

const screens = process.env['WRAPT_SCREENS_DIR'];

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test.beforeEach(async ({ page }) => {
      await page.clock.setFixedTime(new Date('2026-10-28T11:00:00+01:00'));
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
      }, theme);
    });

    test('Companies tab and drawer', async ({ page }) => {
      await page.goto('/web?tab=companies');
      await signInAs(page, 'Maya Lind');
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      const panel = page.getByRole('region', { name: 'Companies on the site' });
      await expect(panel.getByRole('row')).toHaveCount(8);
      await expect(panel.getByText('An orange dot marks a buying signal')).toBeVisible();
      await expect(
        page.getByRole('navigation', { name: 'Web analytics sections' }).getByRole('button', {
          name: /^Companies/,
        }),
      ).toContainText('7');
      const vantage = panel.getByRole('row', { name: /vantage-grid\.example/ });
      await expect(vantage.getByRole('button', { name: 'Add to CRM' })).toBeVisible();
      await page.evaluate(async () => {
        await document.fonts.ready;
      });
      await page.mouse.move(0, 0);
      if (screens) {
        mkdirSync(screens, { recursive: true });
        await page.screenshot({ path: resolve(screens, `companies-${theme}.png`) });
      }

      // Add to CRM turns the row into a chip with its stage.
      await vantage.getByRole('button', { name: 'Add to CRM' }).click();
      const added = panel.getByRole('row', { name: /Vantage Grid/ });
      await expect(added).toContainText('Inbound');
      await expect(added.getByRole('button', { name: 'Add to CRM' })).toHaveCount(0);

      // A row opens the drawer; a person opens the visitor view in the same drawer.
      await panel
        .getByRole('row', { name: /Kestrel Robotics/ })
        .getByText('11')
        .click();
      const drawer = page.getByRole('dialog', { name: 'Kestrel Robotics' });
      await expect(drawer.getByRole('group', { name: 'Pageviews', exact: true })).toContainText(
        '11',
      );
      await expect(drawer.getByRole('button', { name: 'Jonas Weber' })).toBeVisible();
      await page.waitForTimeout(400);
      if (screens)
        await page.screenshot({ path: resolve(screens, `companies-drawer-${theme}.png`) });
      await drawer.getByRole('button', { name: 'Jonas Weber' }).click();
      const visitor = page.getByRole('dialog', { name: 'Jonas Weber' });
      await expect(visitor.getByRole('region', { name: 'Sessions' })).toBeVisible();
      await page.waitForTimeout(400);
      if (screens)
        await page.screenshot({ path: resolve(screens, `companies-visitor-${theme}.png`) });
      await visitor.getByRole('button', { name: 'Kestrel Robotics' }).click();
      await expect(page.getByRole('dialog', { name: 'Kestrel Robotics' })).toBeVisible();
    });
  });
}
