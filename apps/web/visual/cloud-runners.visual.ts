import { expect, test, type Page } from '@playwright/test';
import { signInAs, signInButton } from './mock-sign-in.ts';

/*
 * Cloud runners on Admin > Runners on the mock build (OV4d, mockup `cloud-runners.js`, working
 * rule 6): Add a machine with its choices, the DigitalOcean, AWS, other provider and Kubernetes
 * steps, Advanced, the drawer's Server section, Destroy server and the unpair refusal. Element
 * captures, so the busy threads list behind a dialog never enters a baseline. The DigitalOcean
 * progress is not captured: the mock moves a created server on every poll, so it has no still
 * state (its story and screen tests cover it). The mock's skills, projects and dates are
 * fixed (fictional data, `.example` domains), and the clock is frozen.
 *
 * The temporary runner captures (OV5c) set `wrapt.mock.runners=burst` before the page loads: the
 * mock build then adds the burst servers (`src/mocks/browser.ts`); no other capture has them.
 *
 * Baselines come only from the pinned Linux image (`pnpm visual:docker:update`) or the CI render;
 * none is generated on a developer machine.
 */

async function signIn(page: Page, path: string, theme: 'light' | 'dark', runners?: 'burst') {
  await page.clock.setFixedTime(new Date('2026-10-26T10:00:00+01:00'));
  await page.addInitScript((value) => {
    localStorage.setItem('wrapt.theme', value);
  }, theme);
  // The temporary runner captures: the mock build adds the burst servers when it starts (`browser.ts`).
  if (runners !== undefined)
    await page.addInitScript((value) => {
      localStorage.setItem('wrapt.mock.runners', value);
    }, runners);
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

const openChoices = async (page: Page) => {
  await page.getByRole('button', { name: 'Add a machine' }).click();
  return page.getByRole('dialog', { name: 'Add a machine' });
};
/** Picks a card (enabled once the options are known), goes on and returns the next dialog. */
const choose = async (page: Page, title: string | RegExp, heading: string) => {
  const choices = await openChoices(page);
  const radio = choices.getByRole('radio', { name: title, exact: true });
  await expect(radio).toBeEnabled();
  await radio.click();
  await choices.getByRole('button', { name: 'Continue' }).click();
  return page.getByRole('dialog', { name: heading });
};

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test('add a machine, the choices', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      const dialog = await openChoices(page);
      await expect(dialog.getByRole('radio', { name: 'AWS', exact: true })).toBeEnabled();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`cloud-add-choices-${theme}.png`);
    });

    // `cloud-add-choices-noaddr` is skipped: the mock build cannot switch what Wrapt can offer
    // per test (the stories and the screen tests cover it).

    test('DigitalOcean form', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      const dialog = await choose(page, 'DigitalOcean', 'DigitalOcean');
      await expect(dialog.getByRole('option', { name: 'New York 3 (nyc3)' })).toBeAttached();
      await expect(dialog.getByText('$48 a month')).toBeVisible();
      await dialog.getByLabel('Name').blur();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`cloud-do-form-${theme}.png`);
    });

    test('AWS form', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      const dialog = await choose(page, 'AWS', 'AWS');
      await expect(dialog.getByLabel('Region')).toHaveValue('eu-west-1');
      await dialog.getByLabel('Name').blur();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`cloud-aws-form-${theme}.png`);
    });

    // Temporary runners (OV5c, `mockup/burst-runners.js`). The strip, the drawers and Remove need
    // the burst servers: `wrapt.mock.runners=burst` adds them for these captures only.
    test('a temporary cloud runner, the provider step', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      const dialog = await choose(page, 'A temporary cloud runner', 'Start a temporary runner');
      await expect(dialog.getByRole('radio', { name: 'AWS', exact: true })).toBeEnabled();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`burst-provider-${theme}.png`);
    });

    test('a temporary cloud runner, the DigitalOcean form', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      const step = await choose(page, 'A temporary cloud runner', 'Start a temporary runner');
      await step.getByRole('button', { name: 'Continue' }).click();
      const dialog = page.getByRole('dialog', { name: 'Start a temporary runner' });
      await expect(dialog.getByRole('option', { name: 'New York 3 (nyc3)' })).toBeAttached();
      await expect(dialog.getByLabel('Name')).toHaveAttribute('placeholder', 'burst-1');
      await dialog.getByLabel('Name').blur();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`burst-do-form-${theme}.png`);
    });

    test('temporary runners, the strip', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme, 'burst');
      const strip = page.getByRole('region', { name: 'Temporary runners' });
      await expect(strip.getByText('Busy: 2 threads')).toBeVisible();
      await settle(page);
      await expect(strip).toHaveScreenshot(`burst-strip-${theme}.png`);
    });

    for (const [name, text, shot] of [
      ['burst-1', 'For 3 h 12 min', 'burst-drawer-idle'],
      ['burst-2', '2 threads', 'burst-drawer-busy'],
      ['burst-rel-1', 'Charges continue', 'burst-drawer-released'],
    ] as const)
      test(`temporary runners, the drawer of ${name}`, async ({ page }) => {
        await signIn(page, '/admin/threads.runners', theme, 'burst');
        await page.getByRole('row', { name: `Open ${name}` }).click();
        const drawer = page.getByRole('dialog', { name });
        await expect(
          drawer.getByRole('region', { name: 'Server' }).getByText(text, { exact: false }),
        ).toBeVisible();
        await settle(page);
        await expect(drawer).toHaveScreenshot(`${shot}-${theme}.png`);
      });

    test('temporary runners, Remove', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme, 'burst');
      await page
        .getByRole('region', { name: 'Temporary runners' })
        .getByRole('button', { name: 'Remove burst-1' })
        .click();
      const dialog = page.getByRole('dialog', { name: 'Remove burst-1’s server?' });
      await expect(dialog.getByLabel('Type burst-1 to confirm')).toBeVisible();
      // Filling the input focuses it, so the shot never depends on whether the dialog had focused it
      // yet (as the Destroy server captures do).
      await dialog.getByLabel('Type burst-1 to confirm').fill('burst-1');
      await settle(page);
      await expect(dialog).toHaveScreenshot(`burst-remove-${theme}.png`);
    });

    test('another cloud provider', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      const dialog = await choose(page, 'Another cloud provider', 'Another cloud provider');
      await dialog.getByLabel('Name').fill('hetzner-1');
      await dialog.getByRole('button', { name: 'Create the setup block' }).click();
      await expect(dialog.getByText(/#cloud-config/)).toBeVisible();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`cloud-other-${theme}.png`);
    });

    test('a Kubernetes cluster', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      const dialog = await choose(page, 'A Kubernetes cluster', 'A Kubernetes cluster');
      await dialog.getByLabel('Name').fill('k8s-build');
      await dialog.getByRole('button', { name: 'Create the Helm command' }).click();
      await expect(dialog.getByText(/helm install wrapt-runner-k8s-build/)).toBeVisible();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`cloud-k8s-${theme}.png`);
    });

    test('drawer, the Server section', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('row', { name: 'Open do-build-1' }).click();
      const drawer = page.getByRole('dialog', { name: 'do-build-1' });
      const section = drawer.getByRole('region', { name: 'Server' });
      await expect(section.getByText('Running')).toBeVisible();
      await settle(page);
      await expect(drawer).toHaveScreenshot(`cloud-drawer-server-${theme}.png`);
    });

    test('destroy server, blocked by a running thread', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('row', { name: 'Open do-build-1' }).click();
      await page
        .getByRole('dialog', { name: 'do-build-1' })
        .getByRole('button', { name: 'Destroy server' })
        .click();
      const dialog = page.getByRole('dialog', { name: 'Destroy do-build-1’s server?' });
      await expect(dialog.getByText('TH-212')).toBeVisible();
      await expect(dialog.getByRole('button', { name: 'Destroy server' })).toBeDisabled();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`cloud-destroy-blocked-${theme}.png`);
    });

    // The fixture servers all hold work, so the clear and manual captures use a server made in
    // the test: it serves no runner yet, so its note offers Destroy server (DigitalOcean) or
    // Remove (AWS) and nothing blocks it.
    test('destroy server, clear', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      const form = await choose(page, 'DigitalOcean', 'DigitalOcean');
      await expect(form.getByRole('option', { name: 'New York 3 (nyc3)' })).toBeAttached();
      await form.getByLabel('Name').fill('do-build-3');
      await form.getByRole('button', { name: 'Create server' }).click();
      await page
        .getByRole('dialog', { name: 'Creating do-build-3' })
        .getByRole('button', { name: 'Close' })
        .filter({ hasText: 'Close' })
        .click();
      await page.getByRole('button', { name: 'Destroy server' }).click();
      const dialog = page.getByRole('dialog', { name: 'Destroy do-build-3’s server?' });
      await expect(dialog.getByLabel('Type do-build-3 to confirm')).toBeVisible();
      await dialog.getByLabel('Type do-build-3 to confirm').fill('do-build-3');
      await settle(page);
      await expect(dialog).toHaveScreenshot(`cloud-destroy-clear-${theme}.png`);
    });

    test('destroy server, by hand (AWS)', async ({ page }) => {
      await page.addInitScript(() => {
        window.open = () => null;
      });
      await signIn(page, '/admin/threads.runners', theme);
      const form = await choose(page, 'AWS', 'AWS');
      await form.getByLabel('Name').fill('aws-ci-2');
      await form.getByRole('button', { name: 'Open AWS' }).click();
      await expect(
        page.getByRole('dialog', { name: 'AWS' }).getByText('Waiting for it to pair'),
      ).toBeVisible();
      await page
        .getByRole('dialog', { name: 'AWS' })
        .getByRole('button', { name: 'Close' })
        .filter({ hasText: 'Close' })
        .click();
      await page.getByRole('button', { name: 'Remove' }).click();
      const dialog = page.getByRole('dialog', { name: 'Remove aws-ci-2’s server?' });
      await expect(dialog.getByRole('button', { name: 'Remove' })).toBeVisible();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`cloud-destroy-manual-${theme}.png`);
    });

    test('unpair refused while the server holds work', async ({ page }) => {
      await signIn(page, '/admin/threads.runners', theme);
      await page.getByRole('row', { name: 'Open do-build-2' }).click();
      await page
        .getByRole('dialog', { name: 'do-build-2' })
        .getByRole('button', { name: 'Unpair' })
        .click();
      const dialog = page.getByRole('dialog', { name: 'Unpair do-build-2?' });
      await expect(dialog.getByRole('button', { name: 'Open Destroy server' })).toBeVisible();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`cloud-unpair-refused-${theme}.png`);
    });
  });
}
