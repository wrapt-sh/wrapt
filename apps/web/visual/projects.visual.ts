import { expect, test, type Page } from '@playwright/test';
import { liveDot } from './live-dot.ts';
import { signInAs, signInButton } from './mock-sign-in.ts';

/*
 * Projects (PRD-14, ADR-0112, PJ2, working rule 6): the switcher open, Admin > Projects (list, the
 * five tabs of a project, New project), the no-access state and the module-off state, compared
 * with `mockup/projects.js`. The mock build opts into the mockup's four projects through
 * localStorage; the clock is frozen. Fictional data only.
 *
 * Baselines come only from the pinned Linux image or the CI render.
 */

async function signIn(page: Page, path: string, theme: 'light' | 'dark') {
  await page.clock.setFixedTime(new Date('2026-10-26T10:00:00+01:00'));
  await page.addInitScript((value) => {
    localStorage.setItem('wrapt.theme', value);
    localStorage.setItem('wrapt.mock.projects', 'mockup');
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

    test('switcher open', async ({ page }) => {
      await signIn(page, '/default/tasks', theme);
      await page.getByRole('button', { name: 'Project: Default' }).click();
      const menu = page.getByRole('menu', { name: 'Projects' });
      await expect(menu).toBeVisible();
      // The Threads nav item's live dot arrives with the mock threads read; the baselines show it,
      // and without this wait the bar was captured before it (and every later nav item shifted).
      await liveDot(page);
      await settle(page);
      await expect(page.locator('header').first()).toHaveScreenshot(`switcher-bar-${theme}.png`);
      await expect(menu).toHaveScreenshot(`switcher-menu-${theme}.png`);
    });

    test('projects list', async ({ page }) => {
      await signIn(page, '/admin/projects', theme);
      await expect(page.getByRole('main').getByText('Halcyon')).toBeVisible();
      await settle(page);
      await expect(page.getByRole('main')).toHaveScreenshot(`projects-list-${theme}.png`);
    });

    for (const tab of ['General', 'Modules', 'Members', 'Repos', 'Integrations']) {
      test(`project page ${tab}`, async ({ page }) => {
        await signIn(page, '/admin/projects', theme);
        await page
          .getByRole('row', { name: /Halcyon/ })
          .getByRole('button', { name: 'Open' })
          .click();
        await page.getByRole('button', { name: tab, exact: true }).click();
        // The Repos tab ends with the "Runner for threads" panel (OV4e), which loads after the tab.
        if (tab === 'Repos')
          await expect(page.getByText('Threads in this project run on')).toBeVisible();
        await settle(page);
        await expect(page.getByRole('main')).toHaveScreenshot(
          `project-${tab.toLowerCase()}-${theme}.png`,
        );
      });
    }

    test('project page Repos with GitHub repositories', async ({ page }) => {
      await page.addInitScript(() => {
        localStorage.setItem('wrapt.mock.github', 'connected');
      });
      await signIn(page, '/admin/projects', theme);
      await page
        .getByRole('row', { name: /Halcyon/ })
        .getByRole('button', { name: 'Open' })
        .click();
      await page.getByRole('button', { name: 'Repos', exact: true }).click();
      await expect(page.getByText('From your GitHub connection')).toBeVisible();
      await settle(page);
      await expect(page.getByRole('main')).toHaveScreenshot(`project-repos-github-${theme}.png`);
    });

    test('project runner choice dialog', async ({ page }) => {
      await signIn(page, '/admin/projects', theme);
      await page
        .getByRole('row', { name: /Halcyon/ })
        .getByRole('button', { name: 'Open' })
        .click();
      await page.getByRole('button', { name: 'Repos', exact: true }).click();
      await expect(page.getByText('Threads in this project run on')).toBeVisible();
      await page.getByRole('button', { name: 'Change', exact: true }).click();
      const dialog = page.getByRole('dialog', { name: /^Runner for threads in / });
      await expect(dialog.getByRole('option', { name: /k8s-prod/ })).toBeVisible();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`project-runner-choice-${theme}.png`);
    });

    test('new project', async ({ page }) => {
      await signIn(page, '/admin/projects', theme);
      await page.getByRole('button', { name: 'New project' }).click();
      const dialog = page.getByRole('dialog', { name: 'New project' });
      await expect(dialog).toBeVisible();
      // The Admins pill follows the users list (other people are in this Wrapt).
      await expect(dialog.getByRole('button', { name: 'Admins: Admin: you' })).toBeVisible();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`new-project-${theme}.png`);
    });

    test('new project, repos menu', async ({ page }) => {
      await page.addInitScript(() => {
        localStorage.setItem('wrapt.mock.github', 'connected');
      });
      await signIn(page, '/admin/projects', theme);
      await page.getByRole('button', { name: 'New project' }).click();
      const dialog = page.getByRole('dialog', { name: 'New project' });
      await expect(dialog.getByRole('button', { name: 'Admins: Admin: you' })).toBeVisible();
      await dialog.getByRole('textbox', { name: 'Name' }).fill('Quarry Labs');
      await dialog.getByRole('button', { name: /^Repos: / }).click();
      const menu = page.getByRole('dialog', { name: 'Repos' });
      await menu.getByRole('switch', { name: 'acme-example/billing' }).click();
      await expect(dialog.getByRole('button', { name: 'Repos: billing' })).toBeVisible();
      await liveDot(page);
      await settle(page);
      await expect(page).toHaveScreenshot(`new-project-repos-${theme}.png`);
    });

    test('module is off', async ({ page }) => {
      await signIn(page, '/fernhill/campaigns', theme);
      await expect(page.getByText(/is off in Fernhill/).first()).toBeVisible();
      await settle(page);
      await expect(page.getByRole('main')).toHaveScreenshot(`module-off-${theme}.png`);
    });
  });
}
