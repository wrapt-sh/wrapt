import { expect, test, type Page } from '@playwright/test';
import { liveDot } from './live-dot.ts';
import { signInAs } from './mock-sign-in.ts';

/** The fictional campaigns of the Campaigns mock (MC-1 to MC-8, `mockup/campaigns.js`). */
const LIVE = '/campaigns/MC-1';

async function settled(page: Page) {
  await liveDot(page);
  // The shell keeps other status regions (live announcers); only the loading ones must be gone.
  await expect(page.getByRole('status').filter({ hasText: /^Loading/ })).toHaveCount(0);
  await expect(page.locator('[role="status"][aria-label^="Loading"]')).toHaveCount(0);
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await page.mouse.move(0, 0);
}

async function signIn(page: Page, path: string) {
  await page.goto(path);
  await signInAs(page, 'Maya Lind');
  await expect(page).toHaveURL(path);
}

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test.beforeEach(async ({ page }) => {
      await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
      }, theme);
      await signIn(page, '/campaigns');
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
    });

    test('list', async ({ page }) => {
      await expect(page.getByRole('table', { name: 'Campaigns' })).toBeVisible();
      await expect(page.getByText('LinkedIn ads: pilot program', { exact: true })).toBeVisible();
      await settled(page);
      await expect(page).toHaveScreenshot(`list-${theme}.png`, { fullPage: true });
    });

    test('board', async ({ page }) => {
      await page.goto('/campaigns?view=board');
      await expect(page.getByRole('region', { name: 'Live' })).toBeVisible();
      await expect(page.getByText('LinkedIn ads: pilot program', { exact: true })).toBeVisible();
      await settled(page);
      await expect(page).toHaveScreenshot(`board-${theme}.png`, { fullPage: true });
    });

    test('page overview', async ({ page }) => {
      await page.goto(LIVE);
      await expect(
        page.getByRole('heading', { level: 2, name: 'Thought leadership: dev-tool bloggers' }),
      ).toBeVisible();
      await expect(page.getByRole('region', { name: 'Goal' })).toBeVisible();
      await settled(page);
      await expect(page).toHaveScreenshot(`page-overview-${theme}.png`, { fullPage: true });
    });

    test('page tasks and links', async ({ page }) => {
      await page.goto(`${LIVE}?tab=work`);
      await expect(page.getByRole('region', { name: 'Tracked links' })).toBeVisible();
      await settled(page);
      await expect(page).toHaveScreenshot(`page-work-${theme}.png`, { fullPage: true });
    });

    test('page leads', async ({ page }) => {
      await page.goto(`${LIVE}?tab=leads`);
      await expect(page.getByRole('group', { name: 'Attribution model' })).toBeVisible();
      await settled(page);
      await expect(page).toHaveScreenshot(`page-leads-${theme}.png`, { fullPage: true });
    });

    test('page readout', async ({ page }) => {
      // MC-6 is measuring: its readout windows are the interesting state.
      await page.goto('/campaigns/MC-6?tab=readout');
      await expect(
        page.getByRole('heading', { level: 2, name: 'Launch: report generation' }),
      ).toBeVisible();
      await expect(page.getByText('Loading the readouts…')).toHaveCount(0);
      await settled(page);
      await expect(page).toHaveScreenshot(`page-readout-${theme}.png`, { fullPage: true });
    });

    test('new campaign dialog', async ({ page }) => {
      await page.goto('/campaigns?new=1');
      const dialog = page.getByRole('dialog', { name: 'New campaign', exact: true });
      await expect(dialog).toBeVisible();
      await expect(dialog.getByRole('group', { name: 'Type template' })).toBeVisible();
      await settled(page);
      await expect(page).toHaveScreenshot(`new-campaign-${theme}.png`);
    });

    test('stop dialog', async ({ page }) => {
      await page.goto(`${LIVE}?action=stop`);
      const dialog = page.getByRole('dialog', { name: 'Stop MC-1?', exact: true });
      await expect(dialog).toBeVisible();
      await expect(dialog.getByLabel('Reason (required)')).toBeVisible();
      await settled(page);
      await expect(page).toHaveScreenshot(`stop-dialog-${theme}.png`);
    });

    test('calendar', async ({ page }) => {
      await page.goto('/campaigns?view=calendar');
      await expect(page.getByText('Today', { exact: true }).first()).toBeVisible();
      await expect(
        page.getByRole('button', { name: /LinkedIn ads: pilot program/ }).first(),
      ).toBeVisible();
      await settled(page);
      await expect(page).toHaveScreenshot(`calendar-${theme}.png`, { fullPage: true });
    });

    test('portfolio', async ({ page }) => {
      await page.goto('/campaigns?view=portfolio');
      await expect(page.getByText('Spend vs budget', { exact: false }).first()).toBeVisible();
      await expect(page.getByText('Unattributed ad spend', { exact: true })).toBeVisible();
      await settled(page);
      await expect(page).toHaveScreenshot(`portfolio-${theme}.png`, { fullPage: true });
    });

    test('holdout panel', async ({ page }) => {
      // MC-6 is linked to AB-13 in the mock, so the panel shows the causal lift.
      await page.goto('/campaigns/MC-6?tab=readout');
      const panel = page.getByRole('region', { name: 'Holdout or A/B test' });
      await expect(panel).toBeVisible();
      await expect(page.getByText('Loading the readouts…')).toHaveCount(0);
      await settled(page);
      await expect(panel).toHaveScreenshot(`holdout-panel-${theme}.png`);
    });

    test('peek', async ({ page }) => {
      await page.goto('/campaigns?peek=MC-2');
      const peek = page.getByRole('dialog', { name: 'LinkedIn ads: pilot program', exact: true });
      await expect(peek).toBeVisible();
      await settled(page);
      await expect(page).toHaveScreenshot(`peek-${theme}.png`);
    });
  });
}
