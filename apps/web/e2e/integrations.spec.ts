import { expect, test } from '@playwright/test';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { MAYA_STATE, TOM_STATE } from './support/users.ts';

/*
 * The integrations screens on the real server (integrations-screens F1): Admin > Integrations
 * lists one card per organisation connector of the server's catalog, and Settings > My connections
 * lists the user-scope ones.
 *
 * `dev/e2e.sh` sets no `[integrations]` section and no master key. A development server on the
 * host creates its own key (`config/integrations-master.key`), so Granola, whose secret is the
 * connection's own, is configured: its card shows Not connected with Connect enabled.
 * GitHub and Google need their app settings, so their cards stay Not configured with Connect
 * disabled. Connecting is covered by the component and server tests.
 */

// Configured from the server's own key: Not connected, Connect enabled.
const KEY_ONLY_CONNECTORS = [/^Granola/];

test.describe('as an admin', () => {
  test.use({ storageState: MAYA_STATE });

  test('@SHL-FR-94 @SHL-FR-85 an admin sees the organisation connectors, then My connections', async ({
    page,
  }) => {
    await page.goto('/admin/integrations');

    // The connectors whose secret is the connection's own can be connected at once.
    for (const name of KEY_ONLY_CONNECTORS) {
      const card = page.getByRole('region', { name });
      await expect(card).toBeVisible();
      await expect(card.getByText('Not connected', { exact: true })).toBeVisible();
      await expect(card.getByRole('button', { name: 'Connect' })).toBeEnabled();
    }
    // GitHub needs the App's settings: Not configured, Connect disabled.
    const githubApp = page.getByRole('region', { name: /^GitHub/ });
    await expect(githubApp).toBeVisible();
    await expect(githubApp.getByText('Not configured', { exact: true })).toBeVisible();
    await expect(githubApp.getByRole('button', { name: 'Connect' })).toBeDisabled();
    // Google is a user-scope connector: it is not on the admin screen.
    await expect(page.getByRole('region', { name: /^Google/ })).toHaveCount(0);
    await expectNoSeriousA11yViolations(page);

    // Settings > My connections lists Google, not configured on this server.
    await page.goto('/settings/connections');
    await expect(page.getByRole('heading', { level: 2, name: 'My connections' })).toBeVisible();
    const google = page.getByRole('region', { name: /^Google/ });
    await expect(google).toBeVisible();
    await expect(google.getByText('Not configured', { exact: true })).toBeVisible();
    await expect(google.getByRole('button', { name: 'Connect' })).toBeDisabled();
    // The organisation GitHub connector is admin-only; the person's own login is "GitHub account".
    await expect(page.getByRole('region', { name: 'GitHub', exact: true })).toHaveCount(0);
    const github = page.getByRole('region', { name: 'GitHub account' });
    await expect(github).toBeVisible();
    await expect(github.getByText('Not configured', { exact: true })).toBeVisible();
    await expect(github.getByRole('button', { name: 'Connect' })).toBeDisabled();
    await expectNoSeriousA11yViolations(page);
  });
});

test.describe('as a member', () => {
  test.use({ storageState: TOM_STATE });

  test('@SHL-FR-94 a member opening Admin > Integrations sees the no-access state', async ({
    page,
  }) => {
    await page.goto('/admin/integrations');
    await expect(page.getByText('Admin is for admins')).toBeVisible();
    await expect(page.getByRole('region', { name: /^GitHub/ })).toHaveCount(0);
    await expectNoSeriousA11yViolations(page);
  });
});
