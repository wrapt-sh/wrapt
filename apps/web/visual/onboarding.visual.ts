import { expect, test, type Page } from '@playwright/test';
import { liveDotIfShown } from './live-dot.ts';
import { signInAs } from './mock-sign-in.ts';

/**
 * The onboarding screens (OB2): the checklist, the Invite people dialog and one refusal page; and
 * the GitHub screens of OB3: the optional checklist step, Settings, My connections (the per-person
 * GitHub account card) and Admin, Integrations (the People list on the organization's GitHub card).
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

async function signIn(page: Page, path: string, person: string) {
  await page.goto(path);
  await signInAs(page, person);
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

    test('checklist', async ({ page }) => {
      // Priya Rao is the mock's person who has not finished onboarding: the guard sends her here.
      await signIn(page, '/', 'Priya Rao');
      await expect(page).toHaveURL(/\/welcome$/);
      await expect(page.getByRole('heading', { level: 1, name: 'Set up Wrapt' })).toBeVisible();
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      await settled(page);
      await expect(page).toHaveScreenshot(`checklist-${theme}.png`);
    });

    test('checklist, the optional GitHub step', async ({ page }) => {
      await signIn(page, '/', 'Priya Rao');
      await expect(page).toHaveURL(/\/welcome$/);
      const github = page.locator('[data-step="github"]');
      await expect(
        github.getByRole('heading', { name: 'Connect your GitHub account' }),
      ).toBeVisible();
      await expect(github.getByRole('button', { name: 'Connect GitHub' })).toBeVisible();
      await github.scrollIntoViewIfNeeded();
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      await settled(page);
      await expect(page).toHaveScreenshot(`checklist-github-${theme}.png`);
    });

    test('my connections', async ({ page }) => {
      await signIn(page, '/settings/connections', 'Maya Lind');
      await expect(page.getByRole('heading', { name: 'My connections' })).toBeVisible();
      const card = page.getByRole('region', { name: 'GitHub account' });
      await expect(card.getByRole('button', { name: 'Connect' })).toBeVisible();
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      await settled(page);
      await expect(page).toHaveScreenshot(`settings-connections-${theme}.png`);
    });

    test('admin integrations, people on the GitHub card', async ({ page }) => {
      await signIn(page, '/admin/integrations', 'Maya Lind');
      const card = page.getByRole('region', { name: /^GitHub \(/ });
      await expect(card.getByRole('columnheader', { name: 'People' })).toBeVisible();
      await expect(card.getByText('Ines Moreau')).toBeVisible();
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      await settled(page);
      await expect(page).toHaveScreenshot(`admin-integrations-${theme}.png`);
    });

    test('invite dialog', async ({ page }) => {
      await signIn(page, '/admin/users', 'Maya Lind');
      await page.getByRole('button', { name: 'Invite people' }).click();
      const dialog = page.getByRole('dialog', { name: 'Invite people' });
      await expect(dialog).toBeVisible();
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      await settled(page);
      await expect(page).toHaveScreenshot(`invite-dialog-${theme}.png`);
    });

    test('refusal page', async ({ page }) => {
      await page.goto('/login/refused?reason=invite_expired');
      await expect(
        page.getByRole('heading', { level: 1, name: 'This invite link has expired' }),
      ).toBeVisible();
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      await settled(page);
      await expect(page).toHaveScreenshot(`refused-expired-${theme}.png`);
    });
  });
}
