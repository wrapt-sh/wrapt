import { expect, test, type Page } from '@playwright/test';
import { signInAs, signInButton } from './mock-sign-in.ts';

/*
 * Admin > Plugins: the list, the detail drawer of a plugin with dependents, the Marketplaces tab, the add dialog and the install drawers (PL3b-2), the foundation screens
 * (list tag, drawer, chain dialog, restore dialog; DR2b), on the mock build
 * (working rule 6; compared with mockup/plugins.js). Element captures. The mock's plugins are
 * fixed (fictional data) and the clock is frozen.
 *
 * Baselines come only from the CI render; none is generated on a developer machine.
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

    test('plugin list', async ({ page }) => {
      await signIn(page, '/admin/plugins', theme);
      const panel = page.getByRole('region', { name: 'Installed plugins' });
      await expect(panel.getByRole('columnheader', { name: 'State' })).toBeVisible();
      await expect(panel.getByText('Analytics', { exact: true }).first()).toBeVisible();
      await settle(page);
      await expect(panel).toHaveScreenshot(`plugins-list-${theme}.png`);
    });

    test('plugin drawer with dependents', async ({ page }) => {
      // No first-party plugin requires Analytics any more: the mock worker adds one that does.
      await page.addInitScript(() => {
        localStorage.setItem('wrapt.mock.plugins', 'dependent');
      });
      await signIn(page, '/admin/plugins', theme);
      const panel = page.getByRole('region', { name: 'Installed plugins' });
      await panel.getByText('Analytics', { exact: true }).first().click();
      const drawer = page.getByRole('dialog', { name: 'Analytics' });
      await expect(drawer.getByRole('region', { name: 'Dependents' })).toBeVisible();
      // The slide-in animation must have finished before the capture.
      await page.waitForTimeout(600);
      await settle(page);
      await expect(drawer).toHaveScreenshot(`plugins-drawer-${theme}.png`);
    });

    async function openMarketplaces(page: Page) {
      await signIn(page, '/admin/plugins', theme);
      await page.getByRole('button', { name: 'Marketplaces' }).click();
      const table = page.getByRole('table', { name: 'Marketplaces' });
      await expect(table.getByText('Acme plugins').first()).toBeVisible();
      return page.getByRole('region', { name: 'Marketplaces' });
    }

    test('marketplaces list', async ({ page }) => {
      const panel = await openMarketplaces(page);
      await settle(page);
      await expect(panel).toHaveScreenshot(`plugins-marketplaces-${theme}.png`);
    });

    test('add marketplace dialog', async ({ page }) => {
      await openMarketplaces(page);
      await page.getByRole('button', { name: 'Add marketplace' }).click();
      const dialog = page.getByRole('dialog', { name: 'Add marketplace' });
      await dialog.getByLabel('Git URL').fill('https://git.plugins.example/new-market');
      await dialog.getByRole('button', { name: 'Preview' }).click();
      await expect(
        dialog.getByRole('checkbox', { name: 'I verified these fingerprints' }),
      ).toBeVisible();
      await page.waitForTimeout(600);
      await settle(page);
      await expect(dialog).toHaveScreenshot(`plugins-marketplace-add-${theme}.png`);
    });

    test('marketplace with a pending build', async ({ page }) => {
      await openMarketplaces(page);
      await page
        .getByRole('table', { name: 'Marketplaces' })
        .getByText('Acme plugins')
        .first()
        .click();
      const detail = page.getByRole('region', { name: 'Acme plugins marketplace' });
      await detail
        .getByText('acme.invoice-export', { exact: true })
        .locator('xpath=ancestor::tr')
        .getByRole('button', { name: 'Install' })
        .click();
      const drawer = page.getByRole('dialog', { name: /^Install / });
      await drawer.getByRole('checkbox', { name: 'I reviewed these permissions' }).click();
      await drawer.getByRole('button', { name: 'Record build request' }).click();
      // Once the request is recorded the drawer has two Close buttons (the header X and the
      // footer one, which was Cancel), both doing the same: wait for the record, take the footer.
      await expect(drawer.getByText('Build request recorded.')).toBeVisible();
      await drawer.getByRole('button', { name: 'Close' }).last().click();
      const waiting = detail.getByRole('region', { name: 'Waiting for an admin build' });
      await expect(waiting).toBeVisible();
      await page.waitForTimeout(600);
      await settle(page);
      await expect(detail).toHaveScreenshot(`plugins-marketplace-pending-${theme}.png`);
    });

    test('remove dialog with plugins in use', async ({ page }) => {
      await openMarketplaces(page);
      await page
        .getByRole('table', { name: 'Marketplaces' })
        .getByText('Acme plugins')
        .first()
        .locator('xpath=ancestor::tr')
        .getByRole('button', { name: 'Remove' })
        .click();
      const dialog = page.getByRole('dialog', { name: 'Remove Acme plugins?' });
      await expect(dialog.getByText('Blocking plugins')).toBeVisible();
      await page.waitForTimeout(600);
      await settle(page);
      await expect(dialog).toHaveScreenshot(`plugins-marketplace-remove-${theme}.png`);
    });

    for (const [name, id, file] of [
      ['native plugin', 'acme.invoice-export', 'native'],
      ['upgrade with widened rows', 'acme.sales-digest', 'upgrade'],
    ] as const) {
      test(`install drawer: ${name}`, async ({ page }) => {
        await openMarketplaces(page);
        await page
          .getByRole('table', { name: 'Marketplaces' })
          .getByText('Acme plugins')
          .first()
          .click();
        const detail = page.getByRole('region', { name: 'Acme plugins marketplace' });
        await detail
          .getByText(id, { exact: true })
          .locator('xpath=ancestor::tr')
          .getByRole('button', { name: /^(Install|Update to .*)$/ })
          .click();
        const drawer = page.getByRole('dialog', { name: /^(Install|Update) / });
        await expect(drawer.getByRole('region', { name: 'Signature' })).toBeVisible();
        await expect(drawer.getByRole('region', { name: 'Pinned source' })).toBeVisible();
        await page.waitForTimeout(600);
        await settle(page);
        await expect(drawer).toHaveScreenshot(`plugins-install-${file}-${theme}.png`);
      });
    }

    // Service plugins (PL8-2): the mock worker adds three fictional ones; the panel's own page is
    // answered by the test, as the real service is not reachable from CI.
    async function seedService(page: Page) {
      await page.addInitScript(() => {
        localStorage.setItem('wrapt.mock.plugins', 'service');
      });
    }

    test('service section of a healthy service plugin', async ({ page }) => {
      await seedService(page);
      await signIn(page, '/admin/plugins', theme);
      const panel = page.getByRole('region', { name: 'Installed plugins' });
      await panel.getByText('acme.scoring', { exact: true }).first().click();
      const drawer = page.getByRole('dialog');
      const service = drawer.getByRole('region', { name: 'Service' });
      await expect(service).toBeVisible();
      await expect(
        drawer.getByRole('region', { name: 'Deliveries' }).getByRole('row').nth(1),
      ).toBeVisible();
      await page.waitForTimeout(600);
      await settle(page);
      await expect(drawer).toHaveScreenshot(`plugins-service-${theme}.png`);
    });

    test('deliveries filtered to Dead', async ({ page }) => {
      await seedService(page);
      await signIn(page, '/admin/plugins', theme);
      await page
        .getByRole('region', { name: 'Installed plugins' })
        .getByText('acme.scoring', { exact: true })
        .first()
        .click();
      const deliveries = page.getByRole('dialog').getByRole('region', { name: 'Deliveries' });
      await deliveries.getByRole('button', { name: 'Dead' }).click();
      await expect(deliveries.getByText('HTTP 503')).toBeVisible();
      await expect(deliveries.getByRole('row')).toHaveCount(2);
      await page.waitForTimeout(600);
      await settle(page);
      await expect(deliveries).toHaveScreenshot(`plugins-deliveries-dead-${theme}.png`);
    });

    const PANEL_PATH = '/plugins/acme.scoring/panels/overview';

    test('panel host page, ready', async ({ page }) => {
      await seedService(page);
      await page.route('https://scoring.acme.example/**', (route) =>
        route.fulfill({
          contentType: 'text/html',
          body: '<!doctype html><body style="margin:0;font:14px system-ui;padding:24px;background:Canvas;color:CanvasText"><h1 style="font-size:18px;margin:0 0 8px">Scoring overview</h1><p>Scored this week: 128 leads. Average score 62.</p></body>',
        }),
      );
      await signIn(page, PANEL_PATH, theme);
      const region = page.getByRole('region', {
        name: 'Scoring overview (sandboxed plugin panel)',
      });
      await expect(region).toBeVisible();
      await expect(page.getByRole('status', { name: 'Loading panel' })).toHaveCount(0);
      await expect(
        page.frameLocator('iframe[title="Scoring overview"]').getByText('Scored this week'),
      ).toBeVisible();
      await settle(page);
      await expect(region).toHaveScreenshot(`plugins-panel-ready-${theme}.png`);
    });

    test('panel host page, not reachable', async ({ page }) => {
      await seedService(page);
      // A page that never completes the handshake: the host gives up after its 10 s timer.
      await page.route('https://scoring.acme.example/**', (route) =>
        route.fulfill({ contentType: 'text/html', body: '<!doctype html><body></body>' }),
      );
      await signIn(page, PANEL_PATH, theme);
      await expect(
        page.getByRole('heading', { name: 'Scoring overview is not reachable' }),
      ).toBeVisible({ timeout: 20_000 });
      await settle(page);
      await expect(
        page.getByRole('region', { name: 'Scoring overview (sandboxed plugin panel)' }),
      ).toHaveScreenshot(`plugins-panel-unreachable-${theme}.png`);
    });

    // Foundation plugins (DR2b): the mock worker adds a fictional foundation chain; with
    // 'foundation-off' the foundation is off and what it took down can be switched back on.
    async function seedFoundation(page: Page, scenario: 'foundation' | 'foundation-off') {
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.mock.plugins', value);
      }, scenario);
      await signIn(page, '/admin/plugins', theme);
    }

    test('foundation tag in the list', async ({ page }) => {
      await seedFoundation(page, 'foundation');
      const panel = page.getByRole('region', { name: 'Installed plugins' });
      await expect(panel.getByText('Foundation', { exact: true }).first()).toBeVisible();
      await settle(page);
      await expect(panel).toHaveScreenshot(`plugins-foundation-list-${theme}.png`);
    });

    async function openDirectory(page: Page) {
      await page
        .getByRole('region', { name: 'Installed plugins' })
        .getByText('Directory', { exact: true })
        .first()
        .click();
      return page.getByRole('dialog', { name: 'Directory' });
    }

    test('foundation drawer', async ({ page }) => {
      await seedFoundation(page, 'foundation');
      const drawer = await openDirectory(page);
      await expect(drawer.getByRole('region', { name: 'Required by' })).toBeVisible();
      await expect(drawer.getByRole('region', { name: 'Uses it when installed' })).toBeVisible();
      await page.waitForTimeout(600);
      await settle(page);
      await expect(drawer).toHaveScreenshot(`plugins-foundation-drawer-${theme}.png`);
    });

    test('foundation chain dialog', async ({ page }) => {
      await seedFoundation(page, 'foundation');
      const drawer = await openDirectory(page);
      await drawer.getByRole('button', { name: 'Disable' }).click();
      const dialog = page.getByRole('dialog', {
        name: 'Switch off Directory and 2 plugins that need it?',
      });
      await expect(dialog.getByRole('region', { name: 'Switched off together' })).toBeVisible();
      await expect(dialog.getByRole('region', { name: 'Keep working with less' })).toBeVisible();
      await page.waitForTimeout(600);
      await settle(page);
      await expect(dialog).toHaveScreenshot(`plugins-foundation-chain-${theme}.png`);
    });

    test('foundation restore dialog', async ({ page }) => {
      await seedFoundation(page, 'foundation-off');
      const drawer = await openDirectory(page);
      await drawer.getByRole('button', { name: 'Enable' }).click();
      const dialog = page.getByRole('dialog', { name: 'Switch on Directory' });
      await expect(dialog.getByRole('checkbox', { name: 'People' })).toBeVisible();
      await expect(dialog.getByText('Needs Sheets, which is off')).toBeVisible();
      await page.waitForTimeout(600);
      await settle(page);
      await expect(dialog).toHaveScreenshot(`plugins-foundation-restore-${theme}.png`);
    });
  });
}
