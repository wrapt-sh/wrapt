import { expect, test, type Page } from '@playwright/test';
import { signInAs, signInButton } from './mock-sign-in.ts';

/*
 * The loop dialog's "Plugin tools" group (PL8-4), on the mock build (working rule 6; compared with
 * mockup/views.js `loopPluginTools`). Element captures of the dialog, light and dark: a read tool
 * checked, a write tool that says it is held for review, a tool disabled with its class reason and
 * a saved reference whose plugin dropped the tool, with Remove. The mock's catalog is fixed
 * (fictional data) and the clock is frozen.
 *
 * Baselines come only from the CI render; none is generated on a developer machine.
 */

async function signIn(page: Page, path: string, theme: 'light' | 'dark') {
  await page.clock.setFixedTime(new Date('2026-10-26T10:00:00+01:00'));
  await page.addInitScript((value) => {
    localStorage.setItem('wrapt.theme', value);
    localStorage.setItem('wrapt.mock.loops', 'plugin-tools');
  }, theme);
  await page.goto(path);
  await signInAs(page, 'Maya Lind');
  await expect(signInButton(page)).toHaveCount(0);
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
  await page.waitForLoadState('load');
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
}

const settle = async (page: Page) => {
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await page.mouse.move(0, 0);
};

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test('new loop with plugin tools', async ({ page }) => {
      await signIn(page, '/loops?new=1', theme);
      const dialog = page.getByRole('dialog', { name: 'New loop' });
      await dialog.getByRole('button', { name: 'Custom', exact: true }).click();
      await expect(dialog.getByText('Acme Sync', { exact: true })).toBeVisible();
      await dialog.getByRole('checkbox', { name: /Sync status/ }).check();
      await expect(dialog.getByText(/Held for review/)).toBeVisible();
      await expect(dialog.getByText(/Needs .* access, which you do not hold/)).toBeVisible();
      await page.waitForTimeout(600);
      await settle(page);
      await expect(dialog).toHaveScreenshot(`loops-plugin-tools-new-${theme}.png`);
    });

    test('edit loop with an unavailable plugin tool', async ({ page }) => {
      // A tall viewport, so the whole dialog (the Plugin tools group and the footer) fits.
      await page.setViewportSize({ width: 1440, height: 1600 });
      await signIn(page, '/loops/L-2', theme);
      await page.getByRole('button', { name: 'More actions' }).click();
      await page.getByRole('menuitem', { name: 'Edit' }).click();
      const dialog = page.getByRole('dialog', { name: 'Edit loop' });
      await expect(dialog.getByText('plugin unavailable, kept until you remove it')).toBeVisible();
      await expect(dialog.getByRole('button', { name: 'Remove' })).toBeVisible();
      // L-2 searches the web, so its run holds no data class: the web-access reason, not the caller's.
      await expect(
        dialog.getByText(/Needs .* access, which a loop with web access does not hold/),
      ).toBeVisible();
      await page.waitForTimeout(600);
      await settle(page);
      await expect(dialog).toHaveScreenshot(`loops-plugin-tools-edit-${theme}.png`);
    });
  });
}
