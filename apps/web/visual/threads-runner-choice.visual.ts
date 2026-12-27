import { expect, test, type Page } from '@playwright/test';
import { signInAs, signInButton } from './mock-sign-in.ts';

/*
 * The runner choice of the new-thread composer's machine popover and a thread waiting for its runner on the mock build
 * (OV4e, working rule 6): the popover open with every state (lab-docker online, k8s-prod,
 * mac-mini full, build-box offline, spare-vm never connected, edge-arm draining and greyed); a
 * thread started on the full mac-mini (the mock queues it for the runner, unpinned) with the
 * header chip, the queue line and "Continue on another runner"; and the Continue dialog in its "moved"
 * wording. The "continued" wording needs a thread with a sandbox that waits for its runner, which
 * the screens cannot make, so it has no capture here (the unit tests cover it). Element and page
 * captures; the mock's runners and dates are fixed (fictional data) and the clock is frozen.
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

    test('machine popover open in the new-thread composer', async ({ page }) => {
      await signIn(page, '/threads', theme);
      await page.getByTitle('Where the thread runs').click();
      const popover = page.getByRole('dialog', { name: 'Where the thread runs' });
      await expect(popover.getByRole('button', { name: /edge-arm/ })).toHaveText(/Draining/);
      await expect(popover.getByRole('button', { name: /edge-arm/ })).toBeDisabled();
      await settle(page);
      await expect(popover).toHaveScreenshot(`runner-picker-${theme}.png`);
    });

    test('a thread waiting on a full runner, header chip and queue line', async ({ page }) => {
      await signIn(page, '/threads', theme);
      await page.getByTitle('Where the thread runs').click();
      const popover = page.getByRole('dialog', { name: 'Where the thread runs' });
      await popover.getByRole('button', { name: /mac-mini/ }).click();
      await expect(
        popover.getByText('mac-mini is full (2/2); the thread will start when a slot frees.'),
      ).toBeVisible();
      await page.keyboard.press('Escape');
      await page.getByRole('textbox', { name: 'Message for a new thread' }).fill('Check the links');
      await page.getByRole('button', { name: 'Send' }).click();
      await expect(page).toHaveURL(/\/threads\/TH-\d+/);
      await expect(page.getByTitle('Runner and its limits')).toBeVisible();
      await expect(page.getByRole('status').getByText(/mac-mini is full/)).toBeVisible();
      await expect(page.getByRole('button', { name: 'Continue on another runner' })).toBeVisible();
      await settle(page);
      await expect(page).toHaveScreenshot(`runner-waiting-${theme}.png`);
    });

    test('continue on another runner, a thread that has not started', async ({ page }) => {
      await signIn(page, '/threads', theme);
      await page.getByTitle('Where the thread runs').click();
      await page
        .getByRole('dialog', { name: 'Where the thread runs' })
        .getByRole('button', { name: /mac-mini/ })
        .click();
      await page.keyboard.press('Escape');
      await page.getByRole('textbox', { name: 'Message for a new thread' }).fill('Check the links');
      await page.getByRole('button', { name: 'Send' }).click();
      await expect(page).toHaveURL(/\/threads\/TH-\d+/);
      await page.getByRole('button', { name: 'Continue on another runner' }).click();
      const dialog = page.getByRole('dialog', { name: 'Continue on another runner' });
      await expect(dialog.getByRole('option', { name: /lab-docker/ })).toBeVisible();
      await expect(dialog.getByRole('button', { name: 'Move thread' })).toBeVisible();
      await dialog.getByRole('option', { name: /k8s-prod/ }).click();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`runner-continue-moved-${theme}.png`);
    });
  });
}
