import { expect, test, type Page } from '@playwright/test';
import { liveDot } from './live-dot.ts';
import { signInAs } from './mock-sign-in.ts';

/** The setups on first launch (PRD-15 section 5.5): every question of the CRM's, light and dark. */

const heading = (page: Page, name: string) => page.getByRole('heading', { level: 2, name });

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    async function open(page: Page, scenario: string) {
      await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
      await page.addInitScript(
        ([look, setup]) => {
          localStorage.setItem('wrapt.theme', look ?? '');
          localStorage.setItem('wrapt.mock.setup', setup ?? '');
        },
        [theme, scenario],
      );
      await page.goto('/crm');
      await signInAs(page, 'Maya Lind');
      await expect(heading(page, 'Where do deal values come from?')).toBeVisible();
    }

    async function shot(page: Page, name: string) {
      await expect(page.locator('[role="status"][aria-label^="Loading"]')).toHaveCount(0);
      await liveDot(page);
      await page.evaluate(async () => {
        await document.fonts.ready;
      });
      await page.mouse.move(0, 0);
      await expect(page).toHaveScreenshot(`crm-${name}-${theme}.png`);
    }

    const next = (page: Page) => page.getByRole('button', { name: 'Continue' }).click();

    test('crm: from the first question to a connected account', async ({ page }) => {
      await open(page, 'crm');
      await shot(page, 'values');
      await next(page);
      await expect(heading(page, 'Connect Stripe')).toBeVisible();
      await expect(page.getByLabel('Restricted key')).toBeVisible();
      await shot(page, 'connect');
      await page.getByLabel('Account ID').fill('acct_1Example');
      await page.getByLabel('Restricted key').fill('rk_test_example');
      await page.getByRole('button', { name: 'Connect', exact: true }).click();
      await expect(page.getByRole('group', { name: 'Products a deal can use' })).toBeVisible();
      await shot(page, 'products');
      await next(page);
      await expect(heading(page, 'The CRM is ready')).toBeVisible();
      await shot(page, 'end');
    });

    test('crm: accounts that no project uses yet', async ({ page }) => {
      await open(page, 'crm-accounts');
      await next(page);
      await expect(page.getByRole('list', { name: 'Connected accounts' })).toBeVisible();
      await shot(page, 'accounts');
    });

    test('crm: without analytics', async ({ page }) => {
      await open(page, 'crm-off');
      await shot(page, 'off');
    });

    test('crm: products still being read', async ({ page }) => {
      await open(page, 'crm-reading');
      await next(page);
      await expect(page.getByText('Reading your products')).toBeVisible();
      await shot(page, 'reading');
    });
  });
}
