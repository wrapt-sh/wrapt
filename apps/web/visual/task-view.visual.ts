import { expect, test, type Page } from '@playwright/test';
import { loaded } from './loaded.ts';
import { signInAs } from './mock-sign-in.ts';

/*
 * The task view with real briefs: one-line, medium and
 * long tasks of the mocks' samples (`mocks/task-samples.ts`), in the drawer, on the page and on a
 * phone. Baselines come from CI's pinned Linux image (UI4 D39).
 */
async function settled(page: Page, key: string) {
  const task = page.getByRole('region', { name: `Task ${key}`, exact: true });
  await expect(task.getByRole('button', { name: 'Edit description' })).toBeVisible();
  await expect(task.getByRole('button', { name: 'Start thread' })).toBeVisible();
  await expect(task.locator('[role="status"][aria-label^="Loading"]')).toHaveCount(0);
  await expect(page.getByText('Loading count…', { exact: true })).toHaveCount(0);
  await expect(page.locator('[data-person-avatar="loading"]')).toHaveCount(0);
  // The live dot on Threads comes from a lazy slot plus a counts request, so it can land after the
  // rest of the screen (as in mobile.visual.ts); the baselines show it. By attribute, not by role:
  // an open drawer hides the rail behind it from the accessibility tree.
  await expect(page.locator('[aria-label="Agent threads running"]')).toBeVisible();
  await loaded(page);
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await page.mouse.move(0, 0);
  return task;
}

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    async function open(page: Page, path: string, key: string) {
      // Freeze Date before any navigation/seed, while timers and requestAnimationFrame still run.
      await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
        localStorage.setItem('wrapt.mock.taskSamples', '1');
        localStorage.setItem('wrapt.pwa-hint', '1');
      }, theme);
      await page.goto(path);
      await signInAs(page, 'Maya Lind');
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      return settled(page, key);
    }

    test('minimal: a title and a sentence', async ({ page }) => {
      await open(page, '/tasks?peek=T-501', 'T-501');
      await expect(page).toHaveScreenshot(`drawer-minimal-${theme}.png`);
    });

    test('medium: a marketing task with some fields', async ({ page }) => {
      await open(page, '/tasks?peek=T-505', 'T-505');
      await expect(page).toHaveScreenshot(`drawer-medium-${theme}.png`);
    });

    test('heavy: the agent box shows without scrolling, and the rail stays', async ({ page }) => {
      const task = await open(page, '/tasks?peek=T-503', 'T-503');
      await expect(task.getByRole('button', { name: 'Show full description' })).toBeVisible();
      await expect(task.getByRole('button', { name: 'Start thread' })).toBeInViewport({ ratio: 1 });
      await expect(page).toHaveScreenshot(`drawer-heavy-${theme}.png`);

      const status = task.getByRole('button', { name: /^Set status:/ });
      const before = await status.boundingBox();
      await task.locator('[data-page-scroll]').evaluate((scroller) => {
        scroller.scrollTop = scroller.scrollHeight;
      });
      await expect(task.getByRole('button', { name: /^Comment/ })).toBeInViewport();
      expect(await status.boundingBox()).toEqual(before);
      await expect(page).toHaveScreenshot(`drawer-heavy-scrolled-${theme}.png`);
    });

    test('heavy page', async ({ page }) => {
      const task = await open(page, '/tasks/T-506', 'T-506');
      await expect(task.getByRole('button', { name: 'Start thread' })).toBeInViewport({ ratio: 1 });
      await expect(page).toHaveScreenshot(`page-heavy-${theme}.png`);
    });

    test.describe('phone', () => {
      test.use({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true });

      test('heavy: one column, no sideways scroll', async ({ page }) => {
        const task = await open(page, '/tasks/T-509', 'T-509');
        const overflow = await task
          .locator('[data-page-scroll]')
          .evaluate((scroller) => scroller.scrollWidth - scroller.clientWidth);
        expect(overflow).toBe(0);
        await expect(page).toHaveScreenshot(`phone-heavy-${theme}.png`);
      });
    });
  });
}
