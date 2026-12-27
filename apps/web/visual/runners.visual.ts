import { expect, test, type Page } from '@playwright/test';
import { signInAs, signInButton } from './mock-sign-in.ts';

/*
 * Admin > Runners, the runner drawers and the New runner dialog on the mock build (OS4b-2,
 * ADR-0117 section 5, working rule 6). Element captures, so the busy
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

    test('runners table', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      const panel = page.getByRole('region', { name: 'Runners' });
      await expect(panel.getByRole('row')).toHaveCount(15);
      await expect(panel.getByText('Provider allowlist')).toBeVisible();
      await settle(page);
      await expect(panel).toHaveScreenshot(`runners-table-${theme}.png`);
    });

    test('runner drawer, acknowledged shared runner', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('row', { name: 'Open default' }).click();
      const drawer = page.getByRole('dialog', { name: 'default' });
      await expect(drawer.getByText('Maya Lind')).toBeVisible();
      await settle(page);
      await expect(drawer).toHaveScreenshot(`runner-drawer-${theme}.png`);
    });

    test('runner drawer, risk to acknowledge', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('row', { name: 'Open lab-docker' }).click();
      const drawer = page.getByRole('dialog', { name: 'lab-docker' });
      // Enable is aria-disabled until the risk is acknowledged; clicking it shows why, so force the
      // click past Playwright's actionability check (the unit and browser tests click it the same way).
      await drawer.getByRole('button', { name: 'Enable' }).click({ force: true });
      await expect(drawer.getByText('Acknowledge the risk first')).toBeVisible();
      await settle(page);
      await expect(drawer).toHaveScreenshot(`runner-drawer-acknowledge-${theme}.png`);
    });

    test('runner drawer, secrets', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('row', { name: 'Open k8s-staging' }).click();
      const drawer = page.getByRole('dialog', { name: 'k8s-staging' });
      await expect(drawer.getByText('Not referenced')).toBeVisible();
      await expect(drawer.getByText('Set', { exact: true }).first()).toBeVisible();
      await settle(page);
      await expect(drawer).toHaveScreenshot(`runner-drawer-secrets-${theme}.png`);
    });

    test('runner secret dialog', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('row', { name: 'Open lab-docker' }).click();
      await page
        .getByRole('dialog', { name: 'lab-docker' })
        .getByRole('button', { name: 'Set lab-docker-host' })
        .click();
      const dialog = page.getByRole('dialog', { name: 'Set lab-docker-host' });
      await expect(dialog.getByLabel('Value')).toBeVisible();
      await dialog.getByLabel('Value').fill('tcp://lab.example:2376');
      await settle(page);
      await expect(dialog).toHaveScreenshot(`runner-secret-${theme}.png`);
    });

    test('new runner dialog', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('button', { name: 'Add a machine' }).click();
      const choices = page.getByRole('dialog', { name: 'Add a machine' });
      await choices.getByRole('radio', { name: /^Advanced/ }).click();
      await choices.getByRole('button', { name: 'Continue' }).click();
      const dialog = page.getByRole('dialog', { name: 'Advanced' });
      await expect(dialog.getByLabel('Secret reference')).toBeVisible();
      await dialog.getByLabel('Name').blur();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`runner-new-${theme}.png`);
    });

    test('edit runner dialog', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('row', { name: 'Open k8s-prod' }).click();
      await page
        .getByRole('dialog', { name: 'k8s-prod' })
        .getByRole('button', { name: 'Edit' })
        .click();
      const dialog = page.getByRole('dialog', { name: 'Edit k8s-prod' });
      await expect(dialog.getByLabel('Settings')).toBeVisible();
      // The capture's top row and rounded corners show what lies behind the dialog, under the
      // scrim: the runners table and the runner drawer, whose glyphs land a pixel apart from one
      // run to the next. Hide both (the dialog is portaled to the body, outside `#root`); the
      // baseline is the dialog alone.
      await page.addStyleTag({
        content: '#root, [data-slot="drawer-content"] { visibility: hidden !important; }',
      });
      await settle(page);
      await expect(dialog).toHaveScreenshot(`runner-edit-${theme}.png`);
    });

    test('add a machine dialog, it shows a code', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('button', { name: 'Add a machine' }).click();
      await page
        .getByRole('dialog', { name: 'Add a machine' })
        .getByRole('button', { name: 'Continue' })
        .click();
      const dialog = page.getByRole('dialog', { name: 'Add a machine' });
      await expect(dialog.getByText(/wrapt-install\.sh --runner --sandbox-url/)).toBeVisible();
      await dialog.getByRole('button', { name: 'Find machines on this network' }).click();
      await expect(dialog.getByRole('list', { name: 'Machines found' })).toBeVisible();
      await expect(dialog.getByLabel('Replace an existing runner')).toContainText('lab-docker');
      await settle(page);
      await expect(dialog).toHaveScreenshot(`runner-pair-code-${theme}.png`);
    });

    test('add a machine dialog, set it up with a command', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('button', { name: 'Add a machine' }).click();
      await page
        .getByRole('dialog', { name: 'Add a machine' })
        .getByRole('button', { name: 'Continue' })
        .click();
      const dialog = page.getByRole('dialog', { name: 'Add a machine' });
      await dialog.getByRole('button', { name: 'Set it up with a command' }).click();
      await expect(dialog.getByText('#cloud-config')).toBeVisible();
      await expect(dialog.getByText(/expires in 60 minutes/)).toBeVisible();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`runner-pair-command-${theme}.png`);
    });

    test('add a machine dialog, check the fingerprint', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('row', { name: 'Open attic-server' }).click();
      await page
        .getByRole('dialog', { name: 'attic-server' })
        .getByRole('button', { name: 'Confirm fingerprint' })
        .click();
      const dialog = page.getByRole('dialog', { name: 'Check the fingerprint' });
      await expect(
        dialog.getByText('SHA256:Hy7Z p0Qw Er4T n2Ls Ak9X b6Vc Md3J fUg8 oIe1 Ra5N t7Yu'),
      ).toBeVisible();
      await expect(dialog.getByRole('checkbox', { name: /I understand the risk/ })).toBeVisible();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`runner-pair-fingerprint-${theme}.png`);
    });

    test('runner drawer, pairing waiting for confirmation', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('row', { name: 'Open attic-server' }).click();
      const drawer = page.getByRole('dialog', { name: 'attic-server' });
      await expect(drawer.getByRole('heading', { name: 'Pairing' })).toBeVisible();
      await expect(drawer.getByText('Tom Becker')).toBeVisible();
      await settle(page);
      await expect(drawer).toHaveScreenshot(`runner-drawer-pairing-${theme}.png`);
    });

    test('runner drawer, new controller waiting', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('row', { name: 'Open build-docker' }).click();
      const drawer = page.getByRole('dialog', { name: 'build-docker' });
      await expect(drawer.getByRole('heading', { name: 'New controller' })).toBeVisible();
      await expect(drawer.getByText('Maya Lind')).toBeVisible();
      await settle(page);
      await expect(drawer).toHaveScreenshot(`runner-drawer-new-controller-${theme}.png`);
    });

    test('runner drawer, paired machine', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('row', { name: 'Open studio-mini' }).click();
      const drawer = page.getByRole('dialog', { name: 'studio-mini' });
      await expect(drawer.getByRole('heading', { name: 'Paired machine' })).toBeVisible();
      // Maya confirmed it and acknowledged the shared backend: her name is there twice.
      await expect(drawer.getByText('Maya Lind').first()).toBeVisible();
      await expect(drawer.getByText(/^Connected since \d{2}:\d{2}$/)).toBeVisible();
      await settle(page);
      await expect(drawer).toHaveScreenshot(`runner-drawer-paired-${theme}.png`);
    });

    test('runner drawer, link version refused', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('row', { name: 'Open edge-arm' }).click();
      const drawer = page.getByRole('dialog', { name: 'edge-arm' });
      await expect(drawer.getByRole('heading', { name: 'Paired machine' })).toBeVisible();
      await expect(drawer.getByText('Update this runner.')).toBeVisible();
      await expect(drawer.getByText('192.168.1.64:8097')).toBeVisible();
      await expect(drawer.getByText('Maya Lind').first()).toBeVisible();
      await settle(page);
      await expect(drawer).toHaveScreenshot(`runner-drawer-link-version-${theme}.png`);
    });

    test('runner drawer, link unreachable', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('row', { name: 'Open garage-nuc' }).click();
      const drawer = page.getByRole('dialog', { name: 'garage-nuc' });
      await expect(drawer.getByRole('heading', { name: 'Paired machine' })).toBeVisible();
      await expect(drawer.getByText('Wrapt cannot reach 192.168.1.73:8097.')).toBeVisible();
      await expect(drawer.getByText('Maya Lind').first()).toBeVisible();
      await settle(page);
      await expect(drawer).toHaveScreenshot(`runner-drawer-link-unreachable-${theme}.png`);
    });

    test('the default runner is disabled', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('row', { name: 'Open k8s-prod' }).click();
      const drawer = page.getByRole('dialog', { name: 'k8s-prod' });
      await drawer.getByRole('button', { name: 'Make default' }).click();
      await expect(drawer.getByRole('button', { name: 'Clear' })).toBeVisible();
      await drawer.getByRole('button', { name: 'Disable' }).click();
      await expect(drawer.getByRole('button', { name: 'Enable' })).toBeVisible();
      await page.keyboard.press('Escape');
      const panel = page.getByRole('region', { name: 'Runners' });
      await expect(panel.getByText('The default runner is disabled.')).toBeVisible();
      await settle(page);
      await expect(panel).toHaveScreenshot(`runners-default-disabled-${theme}.png`);
    });

    test('drain dialog, then the draining drawer', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('row', { name: 'Open k8s-prod' }).click();
      // Exact: the success toast is a dialog too, named "k8s-prod is draining. ...".
      const drawer = page.getByRole('dialog', { name: 'k8s-prod', exact: true });
      await drawer.getByRole('button', { name: 'Drain' }).click();
      const dialog = page.getByRole('dialog', { name: 'Drain k8s-prod?' });
      await expect(dialog.getByRole('button', { name: 'Drain runner' })).toBeVisible();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`runner-drain-dialog-${theme}.png`);
      await dialog.getByRole('button', { name: 'Drain runner' }).click();
      await expect(dialog).toHaveCount(0);
      await expect(drawer.getByRole('button', { name: 'Stop draining' })).toBeVisible();
      // The success toast can sit over the drawer while it animates in and out: wait for it to show,
      // then to go, so the drawer alone is the picture.
      const toast = page.locator('[data-slot="toast"]', { hasText: 'k8s-prod is draining' });
      await expect(toast).toBeVisible();
      await expect(toast).toHaveCount(0, { timeout: 20_000 });
      await settle(page);
      await expect(drawer).toHaveScreenshot(`runner-drawer-draining-${theme}.png`);
    });

    test('unpair dialog, then the unpaired drawer', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('row', { name: 'Open lab-docker' }).click();
      // Exact: the success toast is a dialog too, named "lab-docker is unpaired".
      const drawer = page.getByRole('dialog', { name: 'lab-docker', exact: true });
      await drawer.getByRole('button', { name: 'Unpair' }).click();
      const dialog = page.getByRole('dialog', { name: 'Unpair lab-docker?' });
      await expect(dialog.getByText('What still points at it')).toBeVisible();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`runner-unpair-dialog-${theme}.png`);
      await dialog.getByRole('button', { name: 'Unpair runner' }).click();
      await expect(dialog).toHaveCount(0);
      await expect(
        drawer.getByText(/Threads cannot use it and it cannot be turned on again/),
      ).toBeVisible();
      // See the draining test: the toast over the drawer must be gone before the capture.
      const toast = page.locator('[data-slot="toast"]', { hasText: 'lab-docker is unpaired' });
      await expect(toast).toBeVisible();
      await expect(toast).toHaveCount(0, { timeout: 20_000 });
      await settle(page);
      await expect(drawer).toHaveScreenshot(`runner-drawer-unpaired-${theme}.png`);
    });

    test('unpair dialog while a thread runs', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('row', { name: 'Open k8s-prod' }).click();
      await page
        .getByRole('dialog', { name: 'k8s-prod' })
        .getByRole('button', { name: 'Unpair' })
        .click();
      const dialog = page.getByRole('dialog', { name: 'Unpair k8s-prod?' });
      await expect(dialog.getByText('Drain it first: 1 thread is running.')).toBeVisible();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`runner-unpair-running-${theme}.png`);
    });
  });
}
