import { expect, test, type Page } from '@playwright/test';
import { liveDotIfShown } from './live-dot.ts';
import { loaded } from './loaded.ts';
import { signInAs } from './mock-sign-in.ts';

/**
 * The mail screens (ML2, OB4; ADR-0110): the compose dialog, the review card of an agent's draft,
 * the `email.sent` timeline item, the Email line of Settings, My connections (enabled and not
 * enabled) and the optional checklist step. Baselines come from the CI render artifact.
 */

async function settled(page: Page) {
  await expect(page.locator('[role="status"][aria-label^="Loading"]')).toHaveCount(0);
  await expect(page.getByText('Loading…', { exact: true })).toHaveCount(0);
  await loaded(page);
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

/**
 * Maya and Tom already hold their own Google connection (Maya's grants gmail.send, Tom's does not):
 * the mock worker seeds them at boot when this flag is set, so no case drives the OAuth return.
 */
const withGoogle = (page: Page) =>
  page.addInitScript(() => {
    localStorage.setItem('wrapt.mock.google', 'connected');
  });

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test.beforeEach(async ({ page }) => {
      await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
      }, theme);
    });

    test('compose dialog', async ({ page }) => {
      await withGoogle(page);
      await signIn(page, '/crm/companies/C-1', 'Maya Lind');
      await page.getByRole('button', { name: 'Send email', exact: true }).click();
      const dialog = page.getByRole('dialog', { name: 'New email', exact: true });
      await expect(dialog).toBeVisible();
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      // The ref chip behind the dialog shows the task title once it resolves (not while loading).
      await expect(
        page.getByText('Meeting with Kestrel Robotics', { exact: true }).first(),
      ).toBeVisible();
      await settled(page);
      // The module rail (its live Threads dot) and the CRM tab counts load after the page settles: masked.
      await expect(page).toHaveScreenshot(`mail-compose-${theme}.png`, {
        mask: [page.locator('header').first(), page.getByText(/^Contacts/).first()],
      });
    });

    test('review card', async ({ page }) => {
      // PC-48 is seeded by the mock worker; Maya's seeded Google connection holds gmail.send.
      await withGoogle(page);
      await signIn(page, '/inbox/review?item=PC-48', 'Maya Lind');
      await expect(
        page.getByText('Two weeks after your Commit Notes review').first(),
      ).toBeVisible();
      await expect(page.getByRole('button', { name: 'Send from my Gmail' })).toBeVisible();
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      await settled(page);
      await expect(page).toHaveScreenshot(`mail-review-card-${theme}.png`);
    });

    test('timeline item', async ({ page }) => {
      await withGoogle(page);
      await signIn(page, '/crm/companies/C-1', 'Maya Lind');
      await page.getByRole('button', { name: 'Send email', exact: true }).click();
      const dialog = page.getByRole('dialog', { name: 'New email', exact: true });
      await dialog.getByLabel('Subject').fill('Next steps for the pilot');
      await dialog
        .getByLabel('Message')
        .fill('Hi Jonas,\n\nThank you for the call. Notes are attached.');
      await dialog.getByRole('button', { name: 'Send', exact: true }).click();
      await expect(dialog).toHaveCount(0);
      // The timeline's own `email.sent` row (not the Sent panel's). The row alone is captured, so
      // the picture does not depend on the page's scroll offset or the toast.
      const row = page.locator('li[data-kind="email.sent"]').first();
      await expect(row).toBeVisible();
      await expect(row).toContainText('Next steps for the pilot');
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      await settled(page);
      await expect(row).toHaveScreenshot(`mail-timeline-item-${theme}.png`);
    });

    test('connections, email enabled', async ({ page }) => {
      // Maya's seeded Google connection is granted gmail.send.
      await withGoogle(page);
      await signIn(page, '/settings/connections', 'Maya Lind');
      const card = page.getByRole('region', { name: /^Google Calendar \(/ });
      await expect(card.getByText('Enabled', { exact: true })).toBeVisible();
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      await settled(page);
      await expect(card).toHaveScreenshot(`mail-connections-enabled-${theme}.png`);
    });

    test('connections, email not enabled', async ({ page }) => {
      // Tom's seeded Google connection is not granted gmail.send.
      await withGoogle(page);
      await signIn(page, '/settings/connections', 'Tom Becker');
      const card = page.getByRole('region', { name: /^Google Calendar \(/ });
      await expect(card.getByRole('button', { name: 'Enable email' })).toBeVisible();
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      await settled(page);
      await expect(card).toHaveScreenshot(`mail-connections-off-${theme}.png`);
    });

    test('checklist step', async ({ page }) => {
      await signIn(page, '/', 'Priya Rao');
      await expect(page).toHaveURL(/\/welcome$/);
      const step = page.locator('[data-step="email"]');
      await expect(step.getByRole('heading', { name: 'Send email from your Gmail' })).toBeVisible();
      await expect(step.getByRole('button', { name: 'Skip' })).toBeVisible();
      await step.scrollIntoViewIfNeeded();
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      await settled(page);
      await expect(step).toHaveScreenshot(`mail-checklist-step-${theme}.png`);
    });
  });
}
