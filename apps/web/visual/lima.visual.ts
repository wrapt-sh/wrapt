import { expect, test, type Page } from '@playwright/test';
import { signInAs, signInButton } from './mock-sign-in.ts';

/*
 * Admin > Runners, the Lima VM on this computer and its Set up Lima dialog on the mock build
 * (OV4i, working rule 6; mockup `rnLimaPanel`, `MODALS.rnlima`). Element captures. The Lima mock
 * is put in one fixed scenario with `localStorage['wrapt.mock.lima-runner']`, which does not move
 * on while the page is captured; the clock is frozen, so "Running · 4 min" is the same every run.
 * Fictional data only.
 *
 * Baselines come only from the pinned Linux image (`pnpm visual:docker:update`) or the CI render;
 * none is generated on a developer machine.
 */

const LIMA_KEY = 'wrapt.mock.lima-runner';

async function signIn(page: Page, scenario: string, theme: 'light' | 'dark') {
  await page.clock.setFixedTime(new Date('2026-10-26T10:00:00+01:00'));
  await page.addInitScript(
    ([key, value, mode]) => {
      if (key !== undefined && value !== undefined) localStorage.setItem(key, value);
      if (mode !== undefined) localStorage.setItem('wrapt.theme', mode);
    },
    [LIMA_KEY, scenario, theme],
  );
  await page.goto('/admin/threads.runners');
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

const panelOf = (page: Page) => page.getByRole('region', { name: 'Lima VM on this computer' });

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test('lima panel, off', async ({ page }) => {
      await signIn(page, 'off', theme);
      const panel = panelOf(page);
      await expect(panel.getByRole('button', { name: 'Set up Lima' })).toBeVisible();
      await settle(page);
      await expect(panel).toHaveScreenshot(`lima-off-${theme}.png`);
    });

    test('lima panel, setting up', async ({ page }) => {
      await signIn(page, 'setting_up', theme);
      const panel = panelOf(page);
      await expect(panel.getByText('Running · 4 min')).toBeVisible();
      await settle(page);
      await expect(panel).toHaveScreenshot(`lima-setting_up-${theme}.png`);
    });

    test('lima panel, failed', async ({ page }) => {
      await signIn(page, 'failed', theme);
      const panel = panelOf(page);
      await expect(panel.getByText('Put the thread image in the VM did not finish.')).toBeVisible();
      await settle(page);
      await expect(panel).toHaveScreenshot(`lima-failed-${theme}.png`);
    });

    test('lima panel, runner failed', async ({ page }) => {
      await signIn(page, 'controller_failed', theme);
      const panel = panelOf(page);
      await expect(panel.getByRole('button', { name: 'Turn off' })).toBeVisible();
      await settle(page);
      await expect(panel).toHaveScreenshot(`lima-controller_failed-${theme}.png`);
    });

    test('lima panel, running', async ({ page }) => {
      await signIn(page, 'running', theme);
      const panel = panelOf(page);
      await expect(panel.getByRole('button', { name: 'Open runner' })).toBeVisible();
      await expect(panel.getByText('Online')).toBeVisible();
      await settle(page);
      await expect(panel).toHaveScreenshot(`lima-running-${theme}.png`);
    });

    test('lima panel, Lima missing', async ({ page }) => {
      await signIn(page, 'lima_missing', theme);
      const panel = panelOf(page);
      await expect(panel.getByText(/Lima is not installed on this Mac/)).toBeVisible();
      await settle(page);
      await expect(panel).toHaveScreenshot(`lima-lima_missing-${theme}.png`);
    });

    test('lima panel, not a Mac', async ({ page }) => {
      await signIn(page, 'unsupported_os', theme);
      const panel = panelOf(page);
      await expect(panel.getByText(/A Lima VM on this computer is for Macs/)).toBeVisible();
      await settle(page);
      await expect(panel).toHaveScreenshot(`lima-unsupported_os-${theme}.png`);
    });

    test('set up lima dialog', async ({ page }) => {
      await signIn(page, 'off', theme);
      // The table is above the panel, and the page shows through at the dialog's rounded corners:
      // the click must scroll the page with the rows in place.
      await expect(page.getByRole('row', { name: 'Open default' })).toBeVisible();
      await panelOf(page).getByRole('button', { name: 'Set up Lima' }).click();
      const dialog = page.getByRole('dialog', { name: 'Set up Lima' });
      await expect(dialog.getByLabel('CPUs')).toHaveValue('4');
      await expect(dialog.getByRole('button', { name: 'Set up', exact: true })).toBeDisabled();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`lima-setup-dialog-${theme}.png`);
    });
  });
}
