import { expect, test, type Page } from '@playwright/test';
import { signInAs, signInButton } from './mock-sign-in.ts';

/*
 * Admin > Skills, the skill drawer and editor, the project's skills dialog and the new-thread composer's
 * Skills panel on the mock build (ADR-0094, working rule 6). Element captures, so the busy
 * threads list behind a dialog never enters a baseline. The mock's skills, projects and dates are
 * fixed (fictional data, `.example` domains), and the clock is frozen.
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

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test('skills table', async ({ page }) => {
      await signIn(page, '/admin/threads.skills', theme);
      const panel = page.getByRole('region', { name: 'Skills' });
      await expect(panel.getByRole('row')).toHaveCount(7);
      await expect(panel.getByText('release-notes')).toBeVisible();
      await settle(page);
      await expect(panel).toHaveScreenshot(`skills-table-${theme}.png`);
    });

    test('skill drawer', async ({ page }) => {
      await signIn(page, '/admin/threads.skills', theme);
      await page.getByRole('row', { name: 'Open release-notes' }).click();
      const drawer = page.getByRole('dialog', { name: 'release-notes' });
      await expect(drawer.getByRole('heading', { name: 'Release notes' })).toBeVisible();
      await expect(drawer.getByRole('button', { name: 'Restore v1' })).toBeVisible();
      await settle(page);
      await expect(drawer).toHaveScreenshot(`skill-drawer-${theme}.png`);
    });

    test('built-in skill drawer', async ({ page }) => {
      await signIn(page, '/admin/threads.skills', theme);
      await page.getByRole('row', { name: 'Open wrapt-context' }).click();
      const drawer = page.getByRole('dialog', { name: 'wrapt-context' });
      await expect(drawer.getByText(/Built-in skills ship with the thread image/)).toBeVisible();
      await settle(page);
      await expect(drawer).toHaveScreenshot(`skill-drawer-builtin-${theme}.png`);
    });

    test('skill editor', async ({ page }) => {
      await signIn(page, '/admin/threads.skills', theme);
      await page.getByRole('row', { name: 'Open release-notes' }).click();
      await page.getByRole('button', { name: 'Edit', exact: true }).click();
      const dialog = page.getByRole('dialog', { name: 'Edit release-notes' });
      await expect(dialog.getByLabel('Name')).toHaveValue('release-notes');
      await expect(dialog.getByText('scripts/merged-prs.sh')).toBeVisible();
      await dialog.getByLabel('Change note').focus();
      await dialog.getByLabel('Change note').blur();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`skill-editor-${theme}.png`);
    });

    test('new skill dialog', async ({ page }) => {
      await signIn(page, '/admin/threads.skills', theme);
      await page.getByRole('button', { name: 'New skill' }).click();
      const dialog = page.getByRole('dialog', { name: 'New skill' });
      await expect(dialog.getByRole('button', { name: 'Import zip' })).toBeVisible();
      await dialog.getByLabel('Name').blur();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`skill-new-${theme}.png`);
    });

    test('delete skill dialog', async ({ page }) => {
      await signIn(page, '/admin/threads.skills', theme);
      await page.getByRole('row', { name: 'Open release-notes' }).click();
      await page.getByRole('button', { name: 'Delete', exact: true }).click();
      const dialog = page.getByRole('dialog', { name: 'Delete release-notes?' });
      await expect(dialog.getByText(/Used by Default/)).toBeVisible();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`skill-delete-${theme}.png`);
    });

    // PJ5: the legacy Threads project dialog is gone; a project's skills are edited on its page,
    // Admin > Projects > Repos > Edit skills.
    test('project skills dialog', async ({ page }) => {
      await signIn(page, '/admin/projects', theme);
      await page.getByRole('button', { name: 'Open Default', exact: true }).click();
      await page.getByRole('button', { name: 'Repos', exact: true }).click();
      await page.getByRole('button', { name: 'Edit skills' }).click();
      const dialog = page.getByRole('dialog', { name: /Skills for threads in/ });
      await expect(dialog.getByRole('checkbox', { name: 'release-notes' })).toBeChecked();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`project-skills-dialog-${theme}.png`);
    });

    test('new thread skills panel', async ({ page }) => {
      await signIn(page, '/threads', theme);
      await page.getByRole('button', { name: 'Add' }).click();
      await page.getByRole('menuitem', { name: /^Skills/ }).click();
      const panel = page.getByRole('dialog', { name: 'Add' });
      await expect(panel.getByRole('checkbox', { name: 'release-notes' })).toBeChecked();
      await expect(panel.getByText('Built-in, always on')).toBeVisible();
      await settle(page);
      await expect(panel).toHaveScreenshot(`new-thread-skills-${theme}.png`);
    });
  });
}
