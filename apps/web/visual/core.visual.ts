import { expect, test, type Page } from '@playwright/test';
import { signInAs, signInButton } from './mock-sign-in.ts';

/*
 * A Wrapt without plugins (`pnpm visual:build:core`), light and dark at 1440x900: the screens that
 * change when Tasks, Notes, the CRM and the others are not there. The mock server answers as a
 * server without plugins does (`src/mocks/core.ts`), and the clock is frozen.
 */

async function open(page: Page, path: string, theme: 'light' | 'dark') {
  await page.clock.setFixedTime(new Date('2026-10-26T10:00:00+01:00'));
  await page.goto(path);
  await signInAs(page, 'Maya Lind');
  await expect(signInButton(page)).toHaveCount(0);
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
}

async function settle(page: Page) {
  await expect(page.getByRole('status').filter({ hasText: /^(Loading|Reading)/ })).toHaveCount(0);
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await page.mouse.move(0, 0);
}

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test.beforeEach(async ({ page }) => {
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
      }, theme);
    });

    const shot = async (page: Page, name: string) => {
      await settle(page);
      await expect(page).toHaveScreenshot(`core-${name}-${theme}.png`);
    };

    test('home', async ({ page }) => {
      await open(page, '/', theme);
      await page.getByRole('button', { name: /^Needs you/ }).click();
      await expect(page.getByText('Fix the broken links in the docs')).toBeVisible();
      await shot(page, 'home');
    });

    test('threads', async ({ page }) => {
      await open(page, '/threads', theme);
      await expect(page.getByRole('textbox', { name: 'Message for a new thread' })).toBeVisible();
      await expect(page.getByText('Release notes for 2026.10.18')).toBeVisible();
      await shot(page, 'threads');
    });

    test('loops', async ({ page }) => {
      await open(page, '/loops/L-4', theme);
      await expect(page.getByText('2 drafts waiting for approval')).toBeVisible();
      await shot(page, 'loops');
    });

    test('new loop', async ({ page }) => {
      await open(page, '/loops?new=1', theme);
      await expect(page.getByRole('dialog', { name: 'New loop' })).toBeVisible();
      await shot(page, 'new-loop');
    });

    test('inbox', async ({ page }) => {
      await open(page, '/inbox', theme);
      await expect(page.getByText('Fix the broken links in the docs')).toBeVisible();
      await shot(page, 'inbox');
    });

    test('search', async ({ page }) => {
      await open(page, '/threads', theme);
      await expect(page.getByRole('textbox', { name: 'Message for a new thread' })).toBeVisible();
      await page.keyboard.press('ControlOrMeta+k');
      await expect(page.getByRole('option').first()).toBeVisible();
      await shot(page, 'search');
    });

    test('Admin, Plugins', async ({ page }) => {
      await open(page, '/admin/plugins', theme);
      await expect(page.getByText('No plugins installed')).toBeVisible();
      await shot(page, 'admin-plugins');
    });

    test('Admin, Projects', async ({ page }) => {
      await open(page, '/admin/projects', theme);
      await expect(page.getByText('Shared by every project')).toBeVisible();
      await shot(page, 'admin-projects');
    });

    test('a link to a plugin that is not installed', async ({ page }) => {
      await open(page, '/tasks', theme);
      await expect(page.getByRole('heading', { name: 'Tasks is not installed' })).toBeVisible();
      await shot(page, 'not-installed');
    });

    test('setup goes from the use to the AI accounts', async ({ page }) => {
      await page.addInitScript(() => {
        localStorage.setItem('wrapt.mock.auth', 'setup-local');
      });
      await page.goto('/setup');
      await page.getByRole('radio', { name: /Set up a new Wrapt/ }).click();
      await page.getByRole('button', { name: 'Continue' }).click();
      await expect(page.getByRole('heading', { name: 'How will you use Wrapt?' })).toBeVisible();
      await page.getByRole('radio', { name: /Just me, on this/ }).click();
      await shot(page, 'setup-use');
      await page.getByRole('button', { name: 'Continue' }).click();
      await expect(page.getByRole('heading', { name: 'Connect your AI accounts' })).toBeVisible();
      await shot(page, 'setup-ai');
    });
  });
}
