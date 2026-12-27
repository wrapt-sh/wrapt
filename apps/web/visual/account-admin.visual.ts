import { expect, test, type Locator, type Page } from '@playwright/test';
import { liveDotIfShown } from './live-dot.ts';
import { signInAs, signInButton } from './mock-sign-in.ts';

/**
 * My account, Sessions, Admin Sign-in, Admin Instance, the Home checklist card and the Users
 * reset-link dialog (OS6g-2, ADR-0120), light and dark at 1440x900, on the mock build (working
 * rule 6). The mock's people, providers, steps and dates are fixed (fictional data, `.example`
 * domains) and the clock is frozen. Baselines come only from the CI render or the pinned Linux
 * image; none is generated on a developer machine.
 */

async function settled(page: Page) {
  await expect(page.getByRole('status').filter({ hasText: /^Loading/ })).toHaveCount(0);
  await expect(page.locator('[role="status"][aria-label^="Loading"]')).toHaveCount(0);
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await liveDotIfShown(page);
  await page.mouse.move(0, 0);
}

async function show(page: Page, theme: 'light' | 'dark', name: string, target?: Locator) {
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
  await settled(page);
  await expect(target ?? page).toHaveScreenshot(`account-admin-${name}-${theme}.png`);
}

/** Signs in as the mock administrator and opens `path`. */
async function signIn(page: Page, path: string, theme: 'light' | 'dark') {
  await page.goto(path);
  await signInAs(page, 'Maya Lind');
  // The sign-in form is gone once the app has loaded; evaluating during the post-sign-in
  // navigation would destroy the context.
  await expect(signInButton(page)).toHaveCount(0);
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
  await page.waitForLoadState('load');
}

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test.beforeEach(async ({ page }) => {
      await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
      }, theme);
    });

    test.describe('My account', () => {
      test('password', async ({ page }) => {
        await signIn(page, '/settings/account', theme);
        await expect(page.getByRole('heading', { level: 2, name: 'My account' })).toBeVisible();
        await expect(page.getByRole('region', { name: 'Password' })).toBeVisible();
        await show(page, theme, 'account-password');
      });

      test('sign-in methods', async ({ page }) => {
        await signIn(page, '/settings/account', theme);
        const methods = page.getByRole('region', { name: 'Sign-in methods' });
        await expect(methods.getByText('Password', { exact: true }).first()).toBeVisible();
        await methods.scrollIntoViewIfNeeded();
        await show(page, theme, 'account-methods', methods);
      });

      test('sessions', async ({ page }) => {
        await signIn(page, '/settings/sessions', theme);
        await expect(page.getByRole('heading', { level: 2, name: 'Sessions' })).toBeVisible();
        await expect(page.getByRole('table').first()).toBeVisible();
        await show(page, theme, 'sessions');
      });
    });

    test.describe('Admin, Sign-in', () => {
      test('providers, sign-up and requests', async ({ page }) => {
        await signIn(page, '/admin/signin', theme);
        await expect(page.getByRole('table', { name: 'Providers' })).toBeVisible();
        await expect(page.getByRole('region', { name: 'Sign-up' })).toBeVisible();
        await expect(page.getByRole('region', { name: 'Requests' })).toBeVisible();
        await show(page, theme, 'signin-table');
      });

      test('sign-up policy', async ({ page }) => {
        await signIn(page, '/admin/signin', theme);
        const policy = page.getByRole('region', { name: 'Sign-up' });
        await expect(policy).toBeVisible();
        await policy.scrollIntoViewIfNeeded();
        await show(page, theme, 'signin-policy', policy);
      });

      test('requests queue', async ({ page }) => {
        await signIn(page, '/admin/signin', theme);
        const queue = page.getByRole('region', { name: 'Requests' });
        await expect(queue.getByText('jonas.weber@wrapt.example')).toBeVisible();
        await queue.scrollIntoViewIfNeeded();
        await show(page, theme, 'signin-requests', queue);
      });

      test('provider drawer', async ({ page }) => {
        await signIn(page, '/admin/signin', theme);
        await page.getByRole('button', { name: 'Add provider' }).click();
        const drawer = page.getByRole('dialog', { name: 'Add a sign-in provider' });
        await expect(drawer).toBeVisible();
        await show(page, theme, 'signin-drawer');
      });

      test('provider drawer with a test result', async ({ page }) => {
        await signIn(page, '/admin/signin', theme);
        await page.getByRole('button', { name: 'Test Acme SSO', exact: true }).click();
        const drawer = page.getByRole('dialog', { name: 'Acme SSO' });
        await expect(drawer.getByText('All checks passed')).toBeVisible();
        await expect(drawer.getByRole('button', { name: 'Copy', exact: true })).toBeVisible();
        await show(page, theme, 'signin-test-result');
      });
    });

    test.describe('Admin, Instance', () => {
      test('setup status and checklist', async ({ page }) => {
        await signIn(page, '/admin/instance', theme);
        await expect(page.getByRole('region', { name: 'Setup status' })).toBeVisible();
        await expect(page.getByRole('region', { name: 'Checklist' })).toBeVisible();
        await show(page, theme, 'instance-checklist');
      });

      test('demo dataset', async ({ page }) => {
        await signIn(page, '/admin/instance', theme);
        const demo = page.getByRole('region', { name: 'Demo dataset' });
        await expect(demo.getByRole('button', { name: 'Apply demo data' })).toBeVisible();
        await demo.scrollIntoViewIfNeeded();
        await show(page, theme, 'instance-demo', demo);
      });
    });

    test('Users, reset link dialog', async ({ page }) => {
      await signIn(page, '/admin/users', theme);
      await page.getByRole('button', { name: 'Create reset link for Tom Becker' }).click();
      const dialog = page.getByRole('dialog', { name: 'Reset link for Tom Becker' });
      await expect(dialog).toBeVisible();
      await expect(dialog.getByText(/\/reset#token=/)).toBeVisible();
      await show(page, theme, 'users-reset-link');
    });
  });
}
