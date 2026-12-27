import { expect, test, type Page } from '@playwright/test';
import { liveDot } from './live-dot.ts';
import { signInAs } from './mock-sign-in.ts';

/** The ad-spend import screens (CM6d), against `mockup/campaigns.js` (the CM6d block). */

async function settled(page: Page) {
  await liveDot(page);
  await expect(page.getByRole('status').filter({ hasText: /^Loading/ })).toHaveCount(0);
  await expect(page.locator('[role="status"][aria-label^="Loading"]')).toHaveCount(0);
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await page.mouse.move(0, 0);
}

async function signIn(page: Page, path: string) {
  await page.goto(path);
  await signInAs(page, 'Maya Lind');
  await expect(page).toHaveURL(path);
}

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    /** `scenario` is the mock's browser-only switch: none, connect or the connected fixtures. */
    async function open(page: Page, path: string, scenario?: 'none' | 'connect') {
      await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
      await page.addInitScript(
        ([value, mode]) => {
          localStorage.setItem('wrapt.theme', value);
          if (mode) localStorage.setItem('wrapt.mock.adImport', mode);
        },
        [theme, scenario ?? ''] as const,
      );
      await signIn(page, path);
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
    }

    test('ad import, connectors connected', async ({ page }) => {
      await open(page, '/campaigns?view=import');
      await expect(page.getByRole('heading', { name: 'Ad import' })).toBeVisible();
      await expect(page.getByText('Mapping queue', { exact: true }).first()).toBeVisible();
      await settled(page);
      await expect(page).toHaveScreenshot(`import-connected-${theme}.png`, { fullPage: true });
    });

    test('ad import, no connector installed', async ({ page }) => {
      await open(page, '/campaigns?view=import', 'none');
      await expect(page.getByText('No ad connector is connected')).toBeVisible();
      await settled(page);
      await expect(page).toHaveScreenshot(`import-none-${theme}.png`, { fullPage: true });
    });

    test('ad import, installed but not connected', async ({ page }) => {
      await open(page, '/campaigns?view=import', 'connect');
      await expect(page.getByText(/Connect in Admin, Integrations/).first()).toBeVisible();
      await settled(page);
      await expect(page).toHaveScreenshot(`import-connect-${theme}.png`, { fullPage: true });
    });

    test('campaign page with ad sources on', async ({ page }) => {
      await open(page, '/campaigns/MC-2');
      await page.getByRole('switch', { name: 'Show ad sources' }).click();
      await expect(page.getByText('Imported through', { exact: false }).first()).toBeVisible();
      await settled(page);
      await expect(page).toHaveScreenshot(`import-sources-${theme}.png`, { fullPage: true });
    });
  });
}
