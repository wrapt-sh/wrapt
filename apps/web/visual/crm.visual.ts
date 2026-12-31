import { expect, test, type Page } from '@playwright/test';
import { loaded } from './loaded.ts';
import { signInAs } from './mock-sign-in.ts';

const demoCompany = 'Kestrel Robotics';

async function quiet(page: Page) {
  await expect(page.locator('[role="status"][aria-label^="Loading"]')).toHaveCount(0);
  await expect(page.getByText('Loading…', { exact: true })).toHaveCount(0);
  await loaded(page);
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
}

async function pipelineSettled(page: Page) {
  await expect(page.getByRole('group', { name: demoCompany, exact: true })).toBeVisible();
  await expect(page.locator('[data-deal-key]').first()).toBeVisible();
  await quiet(page);
}

for (const theme of ['light', 'dark'] as const) {
  // The module rail is masked: its live Threads dot flickers with the loading of the thread status.
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test.beforeEach(async ({ page }) => {
      // Freeze Date before any navigation/seed, while timers and requestAnimationFrame still run.
      await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
      }, theme);
      await page.goto('/crm');
      await signInAs(page, 'Maya Lind');
      await expect(page).toHaveURL('/crm');
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      await pipelineSettled(page);
    });

    test('pipeline board', async ({ page }) => {
      await page.mouse.move(0, 0);
      await expect(page).toHaveScreenshot(`pipeline-board-${theme}.png`, {
        fullPage: true,
        mask: [page.locator('header').first()],
      });
    });

    test('context menu', async ({ page }) => {
      await page.getByRole('group', { name: demoCompany, exact: true }).click({ button: 'right' });
      const menu = page.getByRole('menu', { name: `${demoCompany} actions`, exact: true });
      await expect(menu).toBeVisible();
      // No submenu is open: the picker popups are dialogs.
      await expect(page.getByRole('dialog')).toHaveCount(0);
      await page.evaluate(async () => {
        await document.fonts.ready;
      });
      // Move the pointer off every menu row so none is hovered.
      await page.mouse.move(0, 0);
      await expect(page).toHaveScreenshot(`context-menu-${theme}.png`, {
        mask: [page.locator('header').first()],
      });
    });

    test('company page', async ({ page }) => {
      await page.goto('/crm/companies/C-1');
      await expect(page.getByRole('heading', { name: demoCompany, exact: true })).toBeVisible();
      await expect(page.getByRole('heading', { name: 'Properties', exact: true })).toBeVisible();
      await quiet(page);
      await expect(page.locator('[data-person-avatar]')).toHaveCount(0);
      // Late data: the sub-nav counts and the linked task's title arrive after the headings.
      await expect(page.getByRole('link', { name: /^Contacts\s*17$/ })).toBeVisible();
      await expect(page.getByRole('link', { name: /^Signals\s*3\s*new$/i })).toBeVisible();
      await expect(
        page.getByText('Meeting with Kestrel Robotics', { exact: true }).first(),
      ).toBeVisible();
      await page.mouse.move(0, 0);
      // The viewport only: the page is two columns under a sticky header bar.
      await expect(page).toHaveScreenshot(`company-page-${theme}.png`, {
        mask: [page.locator('header').first()],
      });
    });

    test('new company', async ({ page }) => {
      await page.getByRole('button', { name: 'New company', exact: true }).click();
      const dialog = page.getByRole('dialog', { name: 'New company', exact: true });
      await expect(dialog).toBeVisible();
      await expect(dialog.getByRole('textbox', { name: 'Company name' })).toBeVisible();
      // The board settled in beforeEach; the open dialog hides it from the accessibility tree.
      await quiet(page);
      await page.mouse.move(0, 0);
      await expect(page).toHaveScreenshot(`new-company-${theme}.png`, {
        mask: [page.locator('header').first()],
      });
    });
  });
}

// CRM pricing (CP2): the mock is in the demo state (Stripe mode, deals on prices, an override).
for (const theme of ['light', 'dark'] as const) {
  test.describe(`pricing ${theme}`, () => {
    test.use({ colorScheme: theme });

    test.beforeEach(async ({ page }) => {
      await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
        localStorage.setItem('wrapt.mock.crmPricingDemo', '1');
      }, theme);
      await page.goto('/crm');
      await signInAs(page, 'Maya Lind');
      await expect(page).toHaveURL('/crm');
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      await pipelineSettled(page);
    });

    test('pipeline board with totals', async ({ page }) => {
      await page.mouse.move(0, 0);
      await expect(page).toHaveScreenshot(`pipeline-board-pricing-${theme}.png`, {
        fullPage: true,
        mask: [page.locator('header').first()],
      });
    });

    test('deal drawer with a tiered price and an override', async ({ page }) => {
      await page.getByRole('button', { name: 'Larkspur Bank', exact: true }).click();
      const drawer = page.getByRole('dialog', { name: 'Larkspur Bank', exact: true });
      await expect(drawer).toBeVisible();
      await expect(drawer.getByText('Reset to computed')).toBeVisible();
      await quiet(page);
      await page.mouse.move(0, 0);
      await expect(page).toHaveScreenshot(`deal-drawer-pricing-${theme}.png`, {
        mask: [page.locator('header').first()],
      });
    });

    test('deal drawer with no price', async ({ page }) => {
      await page.getByRole('button', { name: 'Tessellate AI', exact: true }).click();
      const drawer = page.getByRole('dialog', { name: 'Tessellate AI', exact: true });
      await expect(drawer).toBeVisible();
      await expect(drawer.getByText('Manual value', { exact: true })).toBeVisible();
      await quiet(page);
      await page.mouse.move(0, 0);
      await expect(page).toHaveScreenshot(`deal-drawer-no-price-${theme}.png`, {
        mask: [page.locator('header').first()],
      });
    });

    test('admin pricing screen', async ({ page }) => {
      await page.goto('/admin/crm.pricing');
      await expect(page.getByRole('region', { name: 'CRM pricing', exact: true })).toBeVisible();
      await expect(page.getByText(/Not enough history yet/).first()).toBeVisible();
      await expect(page.getByText(/History suggests/).first()).toBeVisible();
      await quiet(page);
      await page.mouse.move(0, 0);
      await expect(page).toHaveScreenshot(`admin-pricing-${theme}.png`, {
        fullPage: true,
        mask: [page.locator('header').first()],
      });
    });
  });
}
