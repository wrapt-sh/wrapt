import { expect, test, type Page } from '@playwright/test';
import { signInAs, signInButton } from './mock-sign-in.ts';

/*
 * Admin > Account pool with the Account email column, and the Add account dialog with Details
 * expanded, on the mock build (working rule 6). Element captures. The mock's accounts and dates
 * are fixed (fictional data, `.example` domains), and the clock is frozen.
 *
 * Baselines come only from the pinned Linux image (`pnpm visual:docker:update`) or the CI render;
 * none is generated on a developer machine.
 */

async function signIn(page: Page, path: string, theme: 'light' | 'dark') {
  await page.clock.setFixedTime(new Date('2026-10-26T10:00:00+01:00'));
  await page.addInitScript((value) => {
    localStorage.setItem('wrapt.theme', value);
  }, theme);
  await page.goto(path);
  await signInAs(page, 'Maya Lind');
  // The sign-in form is gone once the app has loaded: the theme attribute alone is already set
  // on the sign-in page, and evaluating during the post-sign-in navigation destroys the context.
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

    test('account pool table', async ({ page }) => {
      await signIn(page, '/admin/threads.pool', theme);
      const panel = page.getByRole('region', { name: 'Account pool' });
      await expect(panel.getByRole('columnheader', { name: 'Account email' })).toBeVisible();
      await expect(panel.getByText('claude-1@acme.example')).toBeVisible();
      await settle(page);
      await expect(panel).toHaveScreenshot(`pool-table-${theme}.png`);
    });

    test('add account dialog with details', async ({ page }) => {
      await signIn(page, '/admin/threads.pool', theme);
      await page.getByRole('button', { name: 'Add account' }).click();
      const dialog = page.getByRole('dialog', { name: 'Add account' });
      await dialog.getByRole('button', { name: 'Details (optional)' }).click();
      await expect(dialog.getByLabel('Account email')).toBeVisible();
      await dialog.getByLabel('Credential').blur();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`pool-add-${theme}.png`);
    });
  });
}
