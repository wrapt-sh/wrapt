import { expect, test, type Page } from '@playwright/test';
import { liveDot } from './live-dot.ts';
import { loaded } from './loaded.ts';
import { signInAs } from './mock-sign-in.ts';

const demoCard = '[data-task-key="T-306"]';

async function settled(page: Page) {
  await liveDot(page);
  await expect(page.locator(`#task-board ${demoCard}`)).toBeVisible();
  await expect(page.locator('#task-board [data-slot="kanban-column"]')).toHaveCount(5);
  await expect(page.locator('#task-board [data-task-key]')).toHaveCount(34);
  await expect(page.locator('[role="status"][aria-label^="Loading"]')).toHaveCount(0);
  await expect(page.getByText('Loading count…', { exact: true })).toHaveCount(0);
  await loaded(page);
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await page.mouse.move(0, 0);
}

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test.beforeEach(async ({ page }) => {
      // Freeze Date before any navigation/seed, while timers and requestAnimationFrame still run.
      await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
      }, theme);
      await page.goto('/tasks');
      await signInAs(page, 'Maya Lind');
      await expect(page).toHaveURL('/tasks');
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      await settled(page);
    });

    test('board', async ({ page }) => {
      await expect(page).toHaveScreenshot(`board-${theme}.png`, { fullPage: true });
    });

    // The peek over the board (the full page is the 'task page' test); more in task-view.visual.ts.
    test('drawer', async ({ page }) => {
      await page.goto('/tasks?peek=T-301');
      await expect(page.getByRole('region', { name: 'Task T-301', exact: true })).toBeVisible();
      await expect(
        page.getByText('A fictional workspace improvement for the demo board.', { exact: true }),
      ).toBeVisible();
      await settled(page);
      // The viewport only: the drawer and its scrim are fixed to it, so a full-page capture would
      // show the board below the fold without the scrim.
      await expect(page).toHaveScreenshot(`drawer-${theme}.png`);
    });

    test('task page', async ({ page }) => {
      await page.goto('/tasks/T-301');
      await expect(page.getByRole('region', { name: 'Task T-301', exact: true })).toBeVisible();
      await expect(
        page.getByText('A fictional workspace improvement for the demo board.', { exact: true }),
      ).toBeVisible();
      await expect(page.getByRole('heading', { name: 'Links', exact: true })).toBeVisible();
      await expect(page.locator('[role="status"][aria-label^="Loading"]')).toHaveCount(0);
      await expect(page.getByText('Loading count…', { exact: true })).toHaveCount(0);
      await expect(page.locator('[data-person-avatar]')).toHaveCount(0);
      await liveDot(page);
      await loaded(page);
      await page.evaluate(async () => {
        await document.fonts.ready;
      });
      await page.mouse.move(0, 0);
      // The viewport only, like the drawer: the page is two columns under a header bar.
      await expect(page).toHaveScreenshot(`task-page-${theme}.png`);
    });

    // No masks: the demo data, dates, theme, fonts and pointer position are deterministic.
    test('new task window', async ({ page }) => {
      await page.goto('/tasks?new=1');
      const dialog = page.getByRole('dialog', { name: 'New task', exact: true });
      await expect(dialog).toBeVisible();
      await expect(dialog.getByRole('textbox', { name: 'Title' })).toBeVisible();
      await expect(dialog.getByRole('button', { name: /^Tags/ })).toBeVisible();
      // The board behind the scrim shows assignee avatars. Each is a neutral placeholder until its
      // person resolves, so wait for all of them: otherwise the shot races the directory lookups.
      await expect(page.locator('#task-board [data-task-key]')).toHaveCount(34);
      await expect(page.locator('[data-person-avatar]')).toHaveCount(0);
      await liveDot(page);
      await loaded(page);
      await page.evaluate(async () => {
        await document.fonts.ready;
      });
      await page.mouse.move(0, 0);
      await expect(page).toHaveScreenshot(`new-task-${theme}.png`);
    });

    test('card', async ({ page }) => {
      const card = page
        .locator('[data-slot="kanban-card"]')
        .filter({ has: page.locator(demoCard) });
      await expect(card).toHaveScreenshot(`card-${theme}.png`);
    });

    test('column header', async ({ page }) => {
      const header = page
        .locator('[data-slot="kanban-column"] > header')
        .filter({ has: page.getByRole('heading', { name: /^Backlog\b/ }) });
      await expect(header).toHaveScreenshot(`column-header-${theme}.png`);
    });
  });
}
