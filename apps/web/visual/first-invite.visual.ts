import { expect, test, type Page } from '@playwright/test';
import { signInAs, signInButton } from './mock-sign-in.ts';

/*
 * The first-invite checklist in the Invite people dialog (pending, with a mix of states: done,
 * blocked and needs attention) and the Who pays card of Admin > Account pool with its dialog, on
 * the mock build (OV5d, working rule 6; mockup `fiChecklist`, `fiWhoPaysCard`). Element captures.
 * The mock's data is fixed (fictional data, `.example` domains), nothing is chosen yet, and the
 * clock is frozen.
 *
 * Baselines come only from the pinned Linux image (`pnpm visual:docker:update`) or the CI render;
 * none is generated on a developer machine.
 */

async function signIn(page: Page, path: string, theme: 'light' | 'dark') {
  await page.clock.setFixedTime(new Date('2026-12-02T10:00:00+01:00'));
  await page.addInitScript((value) => {
    localStorage.setItem('wrapt.theme', value);
    // The first invite is still ahead: the mock answers the checklist as pending.
    localStorage.setItem('wrapt.mock.firstInvite', 'pending');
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

    test('checklist dialog', async ({ page }) => {
      await signIn(page, '/admin/users', theme);
      await page.getByRole('button', { name: 'Invite people' }).click();
      const dialog = page.getByRole('dialog', { name: 'Before you invite anyone' });
      await expect(dialog.getByRole('button', { name: 'Move Wrapt' })).toBeVisible();
      await expect(dialog.getByRole('button', { name: 'Send invites' })).toBeDisabled();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`first-invite-checklist-${theme}.png`);
    });

    test('checklist dialog with who pays open', async ({ page }) => {
      await signIn(page, '/admin/users', theme);
      await page.getByRole('button', { name: 'Invite people' }).click();
      const dialog = page.getByRole('dialog', { name: 'Before you invite anyone' });
      await dialog.getByRole('button', { name: 'Choose' }).click();
      await dialog.getByRole('radio', { name: /Pooled seats/ }).click();
      await expect(dialog.getByText('Coming later', { exact: true })).toBeVisible();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`first-invite-who-pays-${theme}.png`);
    });

    test('who pays card', async ({ page }) => {
      await signIn(page, '/admin/threads.pool', theme);
      const card = page.getByRole('region', { name: 'Who pays' });
      await expect(card.getByText('Not chosen yet')).toBeVisible();
      await settle(page);
      await expect(card).toHaveScreenshot(`who-pays-card-${theme}.png`);
    });

    test('who pays dialog', async ({ page }) => {
      await signIn(page, '/admin/threads.pool', theme);
      await page
        .getByRole('region', { name: 'Who pays' })
        .getByRole('button', { name: 'Choose' })
        .click();
      const dialog = page.getByRole('dialog', { name: 'Who pays for AI accounts' });
      await expect(dialog.getByRole('radio', { name: /Company account/ })).toBeVisible();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`who-pays-dialog-${theme}.png`);
    });
  });
}
