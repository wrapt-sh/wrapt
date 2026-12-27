import { expect, test, type Page } from '@playwright/test';
import { liveDotIfShown } from './live-dot.ts';
import { signInAs } from './mock-sign-in.ts';

/**
 * Passkeys (OS6h, ADR-0120 section 3, plan T9), light and dark at 1440x900, against the mockup
 * (`mockup/passkeys.js`, `obSignin`, `confirm-passkey`): Settings > Passkeys in each state, the
 * sign-in card with the passkey button and the step-up confirm page. The mock starts from
 * `localStorage['wrapt.mock.passkeys']` (`empty`, `one`, `off`, `stepup`; see
 * `src/mocks/passkeys.ts`). Baselines come only from the pinned Linux image or CI.
 */

type Scenario = 'several' | 'empty' | 'one' | 'off' | 'stepup';

async function settled(page: Page) {
  await expect(page.getByRole('status').filter({ hasText: /^Loading/ })).toHaveCount(0);
  await expect(page.locator('[role="status"][aria-label^="Loading"]')).toHaveCount(0);
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await liveDotIfShown(page);
  await page.mouse.move(0, 0);
}

async function show(page: Page, theme: 'light' | 'dark', name: string) {
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
  await settled(page);
  await expect(page).toHaveScreenshot(`${name}-${theme}.png`);
}

async function signIn(page: Page, path: string) {
  await page.goto(path);
  await signInAs(page, 'Maya Lind');
}

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    const scenario = async (page: Page, value: Scenario) => {
      await page.addInitScript(
        ([key, name]) => {
          localStorage.setItem(key as string, name as string);
        },
        ['wrapt.mock.passkeys', value],
      );
    };

    test.beforeEach(async ({ page }) => {
      await page.clock.setFixedTime(new Date('2026-11-24T10:00:00+01:00'));
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
      }, theme);
      // The Chromium of the specs has WebAuthn; the add flow is never run here.
    });

    const open = async (page: Page, value: Scenario) => {
      await scenario(page, value);
      await signIn(page, '/settings/passkeys');
      await expect(page.getByRole('region', { name: 'Passkeys' })).toBeVisible();
    };

    test('settings, several passkeys', async ({ page }) => {
      await open(page, 'several');
      await expect(page.getByText('MacBook Touch ID')).toBeVisible();
      await show(page, theme, 'passkeys-several');
    });

    test('settings, empty', async ({ page }) => {
      await open(page, 'empty');
      await expect(page.getByText(/You have no passkeys yet/)).toBeVisible();
      await show(page, theme, 'passkeys-empty');
    });

    test('settings, confirm first', async ({ page }) => {
      await open(page, 'stepup');
      await page.getByRole('button', { name: 'Add a passkey' }).click();
      await expect(page.getByText('Confirm it is you first.')).toBeVisible();
      await show(page, theme, 'passkeys-stepup');
    });

    test('settings, rename', async ({ page }) => {
      await open(page, 'several');
      await page.getByRole('button', { name: 'Rename MacBook Touch ID' }).click();
      await expect(page.getByLabel('Passkey name')).toBeVisible();
      await show(page, theme, 'passkeys-rename');
    });

    test('settings, remove', async ({ page }) => {
      await open(page, 'several');
      await page.getByRole('button', { name: 'Remove Work laptop key' }).click();
      await expect(page.getByText(/You will no longer be able to sign in with it/)).toBeVisible();
      await show(page, theme, 'passkeys-remove');
    });

    test('settings, last sign-in method', async ({ page }) => {
      await open(page, 'one');
      await page.getByRole('button', { name: 'Remove MacBook Touch ID' }).click();
      await page.getByRole('button', { name: 'Remove', exact: true }).click();
      await expect(page.getByText(/This is the only way you can sign in/)).toBeVisible();
      await show(page, theme, 'passkeys-last');
    });

    test('settings, method off', async ({ page }) => {
      await open(page, 'off');
      await expect(page.getByText(/Passkey sign-in is turned off/)).toBeVisible();
      await show(page, theme, 'passkeys-off');
    });

    test('sign-in card with the passkey button', async ({ page }) => {
      // Any scenario value makes the mock's sign-in options offer the passkey.
      await scenario(page, 'several');
      await page.goto('/login');
      await expect(page.getByRole('heading', { level: 1, name: 'Sign in to Acme' })).toBeVisible();
      await expect(page.getByRole('button', { name: 'Sign in with a passkey' })).toBeVisible();
      await show(page, theme, 'passkeys-login');
    });

    test('step-up confirm page', async ({ page }) => {
      await signIn(page, '/login/confirm?return=%2Fsettings%2Fpasskeys');
      await expect(
        page.getByRole('heading', { level: 1, name: 'Confirm it is you' }),
      ).toBeVisible();
      await show(page, theme, 'passkeys-confirm');
    });
  });
}
