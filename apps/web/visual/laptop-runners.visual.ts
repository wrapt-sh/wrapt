import { expect, test, type Locator, type Page } from '@playwright/test';
import { signInAs, signInButton } from './mock-sign-in.ts';

/*
 * Cloud runners made from Wrapt on a computer with no stable address, on Admin > Runners on the
 * mock build (OV4d2, mockup `laptop-servers.js`, working rule 6): Add a machine in both laptop
 * variants, the DigitalOcean steps ending with Connecting to the server and the fingerprint step,
 * the AWS form and its address step in each state, the Kubernetes line and its address step, the
 * drawer's Firewall row and the Destroy dialog's firewall text. Element captures, so the busy
 * threads list behind a dialog never enters a baseline.
 *
 * Only these captures switch the mock: `localStorage['wrapt.mock.cloud']` puts Wrapt on a
 * computer (do-build-1 and do-ann-1 then have the firewall; do-ann-1 holds no work), and
 * `['wrapt.mock.join']` sets where Wrapt's dial stands, so the DigitalOcean progress stays on
 * Connecting to the server and a pasted address reads back as that state; with `joined` the new
 * DigitalOcean runner is listed from the create on, so the fingerprint step finds it, as a real
 * Wrapt's change event would bring it (`mocks/laptop-runners.ts`). The clock is frozen, so a list
 * read once never goes stale behind a dialog.
 *
 * Baselines come only from the pinned Linux image (`pnpm visual:docker:update`) or the CI render;
 * none is generated on a developer machine.
 */

type Cloud = 'no_address' | 'no_address_not_set_up';
type Dial = 'waiting' | 'unreachable' | 'refused' | 'joined' | 'expired';

async function signIn(
  page: Page,
  theme: 'light' | 'dark',
  { cloud = 'no_address', dial = null }: { cloud?: Cloud; dial?: Dial | null } = {},
) {
  await page.clock.setFixedTime(new Date('2026-10-26T10:00:00+01:00'));
  await page.addInitScript(
    ({ mode, where, held }) => {
      localStorage.setItem('wrapt.theme', mode);
      localStorage.setItem('wrapt.mock.cloud', where);
      if (held !== null) localStorage.setItem('wrapt.mock.join', held);
    },
    { mode: theme, where: cloud, held: dial },
  );
  // Open AWS opens no tab in a capture.
  await page.addInitScript(() => {
    window.open = () => null;
  });
  await page.goto('/admin/threads.runners');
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

/** A created server reaches each step on the next read, three seconds apart. */
const SERVER_STEPS = { timeout: 30_000 };

const openChoices = async (page: Page) => {
  await page.getByRole('button', { name: 'Add a machine' }).click();
  return page.getByRole('dialog', { name: 'Add a machine' });
};
/** Picks a card (enabled once the options are known), goes on and returns the next dialog. */
const choose = async (page: Page, title: string, heading: string) => {
  const choices = await openChoices(page);
  const radio = choices.getByRole('radio', { name: title, exact: true });
  await expect(radio).toBeEnabled();
  await radio.click();
  await choices.getByRole('button', { name: 'Continue' }).click();
  return page.getByRole('dialog', { name: heading });
};

/** DigitalOcean's form, filled with do-build-3, and Create server. */
const createDroplet = async (page: Page) => {
  const form = await choose(page, 'DigitalOcean', 'DigitalOcean');
  await expect(form.getByRole('option', { name: 'New York 3 (nyc3)' })).toBeAttached();
  await form.getByLabel('Name').fill('do-build-3');
  await form.getByRole('button', { name: 'Create server' }).click();
};

/** AWS's form, filled with aws-ci-2, and Open AWS: the address step. */
const awsAddressStep = async (page: Page) => {
  const form = await choose(page, 'AWS', 'AWS');
  await form.getByLabel('Name').fill('aws-ci-2');
  await form.getByRole('button', { name: 'Open AWS' }).click();
  const step = page.getByRole('dialog', { name: 'AWS' });
  await expect(step.getByLabel('Server address')).toBeVisible();
  return step;
};

/** Pastes the address and connects; the line under the field says where the dial stands. */
const connect = async (step: Locator) => {
  await step.getByLabel('Server address').fill('198.51.100.20');
  await step.getByRole('button', { name: 'Connect' }).click();
  await expect(step.getByRole('button', { name: 'Change the address' })).toBeVisible();
};

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test('add a machine on a computer, the choices', async ({ page }) => {
      await signIn(page, theme);
      const dialog = await openChoices(page);
      await expect(dialog.getByRole('radio', { name: 'AWS', exact: true })).toBeEnabled();
      // Another cloud provider and the temporary runner, which is not offered on a computer yet.
      await expect(dialog.getByText('Needs Wrapt on a server with its own address.')).toHaveCount(
        2,
      );
      await settle(page);
      await expect(dialog).toHaveScreenshot(`laptop-add-choices-${theme}.png`);
    });

    test('add a machine on a computer not set up, the choices', async ({ page }) => {
      await signIn(page, theme, { cloud: 'no_address_not_set_up' });
      const dialog = await openChoices(page);
      await expect(
        dialog.getByText(
          'Not set up on this computer: the operator still has to set aws_installer_url.',
        ),
      ).toBeVisible();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`laptop-add-choices-not-set-up-${theme}.png`);
    });

    test('DigitalOcean progress, connecting to the server', async ({ page }) => {
      await signIn(page, theme, { dial: 'waiting' });
      await createDroplet(page);
      const progress = page.getByRole('dialog', { name: 'Creating do-build-3' });
      await expect(progress.locator('li[aria-current="step"]')).toHaveText(
        /Connecting to the server/,
        SERVER_STEPS,
      );
      await expect(
        progress.getByText('Keep Wrapt open on this computer until the runner pairs.'),
      ).toBeVisible();
      await settle(page);
      await expect(progress).toHaveScreenshot(`laptop-do-connecting-${theme}.png`);
    });

    test('DigitalOcean, check the fingerprint', async ({ page }) => {
      await signIn(page, theme, { dial: 'joined' });
      await createDroplet(page);
      const dialog = page.getByRole('dialog', { name: 'Check the fingerprint' });
      await expect(dialog.getByText(/Recovery Console/)).toBeVisible(SERVER_STEPS);
      await expect(dialog.getByText('do-build-3 is paired but not enabled.')).toBeVisible();
      // The runner is found: the risk to accept, and Confirm once it is accepted.
      const risk = dialog.getByRole('checkbox', { name: /I understand the risk/ });
      await expect(risk).toBeVisible();
      const confirm = dialog.getByRole('button', { name: 'Confirm and enable' });
      await expect(confirm).toHaveAttribute('aria-disabled', 'true');
      await settle(page);
      await expect(dialog).toHaveScreenshot(`laptop-do-fingerprint-${theme}.png`);
      await risk.click();
      await expect(confirm).toBeEnabled();
    });

    test('AWS form on a computer', async ({ page }) => {
      await signIn(page, theme);
      const dialog = await choose(page, 'AWS', 'AWS');
      await expect(dialog.getByLabel('Region')).toHaveValue('eu-west-1');
      await expect(dialog.getByText(/the stack opens only that port/)).toBeVisible();
      await dialog.getByLabel('Name').blur();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`laptop-aws-form-${theme}.png`);
    });

    test('AWS address step, empty', async ({ page }) => {
      await signIn(page, theme);
      const step = await awsAddressStep(page);
      await expect(step.getByRole('button', { name: 'Open AWS again' })).toBeVisible();
      await settle(page);
      await expect(step).toHaveScreenshot(`laptop-aws-address-${theme}.png`);
    });

    test('AWS address step, connecting', async ({ page }) => {
      await signIn(page, theme);
      const step = await awsAddressStep(page);
      await connect(step);
      await expect(step.getByText('Connecting to 198.51.100.20:8097…')).toBeVisible();
      await settle(page);
      await expect(step).toHaveScreenshot(`laptop-aws-connecting-${theme}.png`);
    });

    test('AWS address step, cannot reach the server yet', async ({ page }) => {
      await signIn(page, theme, { dial: 'unreachable' });
      const step = await awsAddressStep(page);
      await connect(step);
      await expect(step.getByText(/Wrapt cannot reach 198\.51\.100\.20:8097 yet/)).toBeVisible();
      await settle(page);
      await expect(step).toHaveScreenshot(`laptop-aws-unreachable-${theme}.png`);
    });

    test('AWS address step, something else answered', async ({ page }) => {
      await signIn(page, theme, { dial: 'refused' });
      const step = await awsAddressStep(page);
      await connect(step);
      await expect(
        step.getByText('Something else answered at 198.51.100.20:8097. Check the address.'),
      ).toBeVisible();
      await settle(page);
      await expect(step).toHaveScreenshot(`laptop-aws-refused-${theme}.png`);
    });

    test('AWS address step, connected', async ({ page }) => {
      await signIn(page, theme, { dial: 'joined' });
      const step = await awsAddressStep(page);
      await connect(step);
      await expect(
        step.getByText('Connected to 198.51.100.20:8097. Waiting for the runner to pair.'),
      ).toBeVisible();
      await settle(page);
      await expect(step).toHaveScreenshot(`laptop-aws-joined-${theme}.png`);
    });

    test('AWS address step, the link expired', async ({ page }) => {
      await signIn(page, theme, { dial: 'expired' });
      const step = await awsAddressStep(page);
      await connect(step);
      await expect(
        step.getByText(
          'The link expired before the server paired. Destroy it and create a new one.',
        ),
      ).toBeVisible();
      await settle(page);
      await expect(step).toHaveScreenshot(`laptop-aws-expired-${theme}.png`);
    });

    test('a Kubernetes cluster on a computer, the Helm line', async ({ page }) => {
      await signIn(page, theme);
      const dialog = await choose(page, 'A Kubernetes cluster', 'A Kubernetes cluster');
      await dialog.getByLabel('Name').fill('k8s-build');
      await dialog.getByRole('button', { name: 'Create the Helm command' }).click();
      await expect(dialog.getByText(/--set linkService=LoadBalancer/)).toBeVisible();
      await expect(dialog.getByText(/Run it on this computer,/)).toBeVisible();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`laptop-k8s-${theme}.png`);
    });

    test('a Kubernetes cluster on a computer, the address step', async ({ page }) => {
      await signIn(page, theme);
      const dialog = await choose(page, 'A Kubernetes cluster', 'A Kubernetes cluster');
      await dialog.getByLabel('Name').fill('k8s-build');
      await dialog.getByRole('button', { name: 'Create the Helm command' }).click();
      await expect(dialog.getByText(/--set linkService=LoadBalancer/)).toBeVisible();
      await dialog.getByRole('button', { name: 'I have run it' }).click();
      await expect(dialog.getByLabel('Server address')).toBeVisible();
      await expect(dialog.getByText(/get service wrapt-runner-link/)).toBeVisible();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`laptop-k8s-address-${theme}.png`);
    });

    test('drawer, the Firewall row', async ({ page }) => {
      await signIn(page, theme);
      await page.getByRole('row', { name: 'Open do-build-1' }).click();
      const drawer = page.getByRole('dialog', { name: 'do-build-1' });
      const section = drawer.getByRole('region', { name: 'Server' });
      await expect(section.getByText('Running')).toBeVisible();
      await expect(section.getByText('Only port 8097 is open')).toBeVisible();
      await settle(page);
      await expect(drawer).toHaveScreenshot(`laptop-drawer-firewall-${theme}.png`);
    });

    // do-ann-1 is in another person's DigitalOcean account and holds no work in the laptop world:
    // the manual form, which names the firewall to delete with the droplet (mockup `lap-dx`).
    test('destroy server, by hand, names the firewall', async ({ page }) => {
      await signIn(page, theme);
      await page.getByRole('row', { name: 'Open do-ann-1' }).click();
      await page
        .getByRole('dialog', { name: 'do-ann-1' })
        .getByRole('button', { name: 'Destroy server' })
        .click();
      const dialog = page.getByRole('dialog', { name: 'Retire the runners on do-ann-1’s server?' });
      await expect(dialog.getByRole('checkbox', { name: 'I will delete it myself' })).toBeVisible();
      await expect(dialog.getByText(/Delete the droplet and its firewall/)).toBeVisible();
      await settle(page);
      await expect(dialog).toHaveScreenshot(`laptop-destroy-manual-${theme}.png`);
    });

    // A server made in the test serves no runner yet, so nothing blocks Destroy server (as in the
    // cloud runner captures); made from a computer, it has the firewall.
    test('destroy server, deletes the firewall too', async ({ page }) => {
      await signIn(page, theme, { dial: 'waiting' });
      await createDroplet(page);
      await page
        .getByRole('dialog', { name: 'Creating do-build-3' })
        .getByRole('button', { name: 'Close' })
        .filter({ hasText: 'Close' })
        .click();
      await page.getByRole('button', { name: 'Destroy server' }).click();
      const dialog = page.getByRole('dialog', { name: 'Destroy do-build-3’s server?' });
      await expect(dialog.getByLabel('Type do-build-3 to confirm')).toBeVisible();
      await expect(
        dialog.getByText(/deletes the server and its firewall at DigitalOcean/),
      ).toBeVisible();
      await dialog.getByLabel('Type do-build-3 to confirm').fill('do-build-3');
      await settle(page);
      await expect(dialog).toHaveScreenshot(`laptop-destroy-clear-${theme}.png`);
    });
  });
}
