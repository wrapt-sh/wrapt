import { expect, test, type Page } from '@playwright/test';
import { signInAs } from './mock-sign-in.ts';

/**
 * Email delivery (OS6j, ADR-0120 step 8): Admin, Email delivery in its states, light and dark at
 * 1440x900. The mock instance's mail scenario is `localStorage['wrapt.mock.mail']` (`smtp`,
 * `config`, `no-vault`, `fails`; see `src/mocks/setup-fixtures.ts`).
 */

type Scenario = 'smtp' | 'config' | 'no-vault' | 'fails';

async function settled(page: Page) {
  await expect(page.getByRole('status').filter({ hasText: /^Loading/ })).toHaveCount(0);
  await expect(page.locator('[role="status"][aria-label^="Loading"]')).toHaveCount(0);
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await page.mouse.move(0, 0);
}

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    const scenario = async (page: Page, mail: Scenario) => {
      await page.addInitScript(
        ([key, value]) => {
          localStorage.setItem(key, value);
        },
        ['wrapt.mock.mail', mail] as const,
      );
    };

    test.beforeEach(async ({ page }) => {
      await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
      }, theme);
    });

    test.describe('Admin, Email delivery', () => {
      const open = async (page: Page, mail: Scenario) => {
        await scenario(page, mail);
        await page.goto('/admin/email');
        await signInAs(page, 'Maya Lind');
        await expect(page).toHaveURL(/\/admin\/email$/);
        await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      };
      const capture = async (page: Page, name: string) => {
        await settled(page);
        await expect(page).toHaveScreenshot(`email-delivery-${name}-${theme}.png`, {
          fullPage: true,
          mask: [page.locator('header').first()],
        });
      };

      test('SMTP with a saved password', async ({ page }) => {
        await open(page, 'smtp');
        await expect(page.getByLabel('SMTP host')).toHaveValue('smtp.wrapt.example');
        await expect(page.getByRole('button', { name: 'Replace' })).toBeVisible();
        await capture(page, 'smtp');
      });

      test('set in the server configuration', async ({ page }) => {
        await open(page, 'config');
        await expect(page.getByText(/server configuration/i).first()).toBeVisible();
        await capture(page, 'config');
      });

      test('test message sent', async ({ page }) => {
        await open(page, 'smtp');
        await page.getByRole('button', { name: 'Send me a test message' }).click();
        await expect(page.getByText('Sent', { exact: true })).toBeVisible();
        await capture(page, 'test-sent');
      });

      test('test message failed', async ({ page }) => {
        await open(page, 'fails');
        await page.getByRole('button', { name: 'Send me a test message' }).click();
        await expect(page.getByText('Failed', { exact: true })).toBeVisible();
        await capture(page, 'test-failed');
      });

      test('no vault key', async ({ page }) => {
        await open(page, 'no-vault');
        await page.getByRole('button', { name: 'SMTP' }).click();
        await expect(page.getByText(/WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY/).first()).toBeVisible();
        await capture(page, 'no-vault');
      });
    });
  });
}
