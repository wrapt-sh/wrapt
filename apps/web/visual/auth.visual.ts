import { expect, test, type Page } from '@playwright/test';

/**
 * The sign-in, sign-up, reset and invite screens (OS6g-1, ADR-0120), light and dark at
 * 1440x900. Which methods the mock instance offers is `localStorage['wrapt.mock.auth']`
 * (`all`, `all-link`, `link`, `google`, `none`; see `src/mocks/auth.ts`). Setup is in
 * `setup-v3.visual.ts`.
 */

type Scenario = 'all' | 'all-link' | 'link' | 'google' | 'none';

async function settled(page: Page) {
  await expect(page.getByRole('status').filter({ hasText: /^Loading/ })).toHaveCount(0);
  await expect(page.locator('[role="status"][aria-label^="Loading"]')).toHaveCount(0);
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await page.mouse.move(0, 0);
}

async function show(page: Page, theme: 'light' | 'dark', name: string) {
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
  await settled(page);
  await expect(page).toHaveScreenshot(`${name}-${theme}.png`);
}

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    const scenario = async (page: Page, value: Scenario) => {
      await page.addInitScript(
        ([key, name]) => {
          localStorage.setItem(key as string, name as string);
        },
        ['wrapt.mock.auth', value],
      );
    };

    test.beforeEach(async ({ page }) => {
      await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
      }, theme);
    });

    test('login, all methods', async ({ page }) => {
      await scenario(page, 'all');
      await page.goto('/login');
      await expect(page.getByRole('heading', { level: 1, name: 'Sign in to Acme' })).toBeVisible();
      await expect(page.getByRole('button', { name: 'Sign in with Google' })).toBeVisible();
      await show(page, theme, 'auth-login-all');
    });

    // No screenshot of "login, Google only": with one provider the page continues to it by itself,
    // and in mock mode the service worker takes that navigation out of Playwright's reach, so the
    // capture would race the redirect. `LoginPage.test.tsx` covers the screen.

    test('login, no method enabled', async ({ page }) => {
      await scenario(page, 'none');
      await page.goto('/login');
      await expect(
        page.getByRole('heading', { level: 1, name: 'Sign-in is not configured' }),
      ).toBeVisible();
      await show(page, theme, 'auth-login-none');
    });

    test('login, all methods and the email link', async ({ page }) => {
      await scenario(page, 'all-link');
      await page.goto('/login');
      await expect(page.getByRole('button', { name: 'Email me a sign-in link' })).toBeVisible();
      await show(page, theme, 'auth-login-all-link');
    });

    test('login, email link only', async ({ page }) => {
      await scenario(page, 'link');
      await page.goto('/login');
      await expect(
        page.getByRole('heading', { level: 1, name: 'Email me a sign-in link' }),
      ).toBeVisible();
      await show(page, theme, 'auth-login-link-only');
    });

    test('email link, check your email', async ({ page }) => {
      await scenario(page, 'all-link');
      await page.goto('/login');
      await page.getByRole('button', { name: 'Email me a sign-in link' }).click();
      await page.getByLabel('Email').fill('lena.brandt@wrapt.example');
      await page.getByRole('button', { name: 'Send the link' }).click();
      await expect(page.getByRole('heading', { level: 1, name: 'Check your email' })).toBeVisible();
      await show(page, theme, 'auth-magic-sent');
    });

    test('email link, finish signing in', async ({ page }) => {
      await scenario(page, 'all-link');
      await page.goto('/login/magic#token=wpm_token_example');
      await expect(
        page.getByRole('heading', { level: 1, name: 'Finish signing in to Acme' }),
      ).toBeVisible();
      await show(page, theme, 'auth-magic-confirm');
    });

    test('email link, expired or used', async ({ page }) => {
      await scenario(page, 'all-link');
      await page.goto('/login/magic#token=expired-token-example');
      await page.getByRole('button', { name: 'Sign in' }).click();
      await expect(
        page.getByRole('heading', { level: 1, name: 'This link has expired or was already used' }),
      ).toBeVisible();
      await show(page, theme, 'auth-magic-bad');
    });

    test('email link, wrong browser', async ({ page }) => {
      await scenario(page, 'all-link');
      await page.goto('/login/magic#token=wrong-browser-token-example');
      await page.getByRole('button', { name: 'Sign in' }).click();
      await expect(
        page.getByRole('heading', {
          level: 1,
          name: 'Open the link in the browser where you asked for it',
        }),
      ).toBeVisible();
      await show(page, theme, 'auth-magic-wrong');
    });

    test('reset, request', async ({ page }) => {
      await scenario(page, 'all');
      await page.goto('/reset');
      await expect(
        page.getByRole('heading', { level: 1, name: 'Reset your password' }),
      ).toBeVisible();
      await show(page, theme, 'auth-reset-request');
    });

    test('reset, choose a new password', async ({ page }) => {
      await scenario(page, 'all');
      await page.goto('/reset#token=reset-token-example');
      await expect(
        page.getByRole('heading', { level: 1, name: 'Choose a new password' }),
      ).toBeVisible();
      await page.getByLabel('New password').fill('short');
      await show(page, theme, 'auth-reset-set');
    });

    test('signup, request', async ({ page }) => {
      await scenario(page, 'all');
      await page.goto('/signup');
      await expect(
        page.getByRole('heading', { level: 1, name: 'Request access to Acme' }),
      ).toBeVisible();
      await show(page, theme, 'auth-signup-request');
    });

    test('signup, check your email', async ({ page }) => {
      await scenario(page, 'all');
      await page.goto('/signup');
      await page.getByLabel('Email').fill('lena.brandt@wrapt.example');
      await page.getByRole('button', { name: 'Send the link' }).click();
      await expect(page.getByRole('heading', { level: 1, name: 'Check your email' })).toBeVisible();
      await show(page, theme, 'auth-signup-sent');
    });

    test('invite, with a password', async ({ page }) => {
      await scenario(page, 'all');
      await page.goto('/invite#hrn_inv_password_example');
      await expect(page.getByRole('button', { name: 'Join with a password' })).toBeVisible();
      await show(page, theme, 'auth-invite-password');
    });
  });
}
