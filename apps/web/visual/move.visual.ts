import { expect, test, type Page } from '@playwright/test';
import { liveDotIfShown } from './live-dot.ts';
import { signInAs, signInButton } from './mock-sign-in.ts';

/**
 * Settings > Move Wrapt, the moving banner, and the two full pages of a move (OV4f, ADR-0125),
 * light and dark at 1440x900, on the mock build (working rule 6). They compare with
 * `mockup/move.js` (`moveBody`, `mvFull`, the banner). The mock's people, threads, sizes and dates
 * are fixed (fictional data, `.example` domains) and the clock is frozen. The scenario is the
 * storage key `wrapt.mock.move` (`src/mocks/move.ts`). Baselines come only from the CI render or
 * the pinned Linux image; none is generated on a developer machine.
 */

type Scenario =
  | 'connect'
  | 'checks-blocked'
  | 'checks-clear'
  | 'moving'
  | 'failed'
  | 'failed-offline'
  | 'ready'
  | 'moved'
  | 'moved-unconfirmed'
  | 'moved-warning'
  | 'receiving'
  | 'receiving-waiting'
  | 'receiving-keys'
  | 'receiving-ready'
  | 'banner'
  | 'where-not-set-up'
  | 'where-server'
  | 'do-no-account'
  | 'server-creating'
  | 'server-installing'
  | 'server-dns'
  | 'server-tls'
  | 'server-answering'
  | 'server-ready'
  | 'server-failed-size'
  | 'server-failed-fresh'
  | 'server-gone'
  | 'await-waiting'
  | 'await-expired'
  | 'checks-runners'
  | 'checks-computer'
  | 'arrived'
  | 'paired-pick'
  | 'paired-none'
  | 'paired-stepup'
  | 'paired-installing'
  | 'paired-failed'
  | 'paired-ready';

/** The server the mock remembers across a reload (`RESUME_SERVER` of `src/mocks/move.ts`). */
const RESUME_SERVER = '0198a1c4-0000-7000-8000-0000000000f1';

async function settled(page: Page) {
  await expect(page.getByRole('status').filter({ hasText: /^Loading/ })).toHaveCount(0);
  await expect(page.locator('[role="status"][aria-label^="Loading"]')).toHaveCount(0);
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await liveDotIfShown(page);
  await page.mouse.move(0, 0);
}

async function show(page: Page, theme: 'light' | 'dark', name: string, fullPage = false) {
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
  await settled(page);
  await expect(page).toHaveScreenshot(`move-${name}-${theme}.png`, { fullPage });
}

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test.beforeEach(async ({ page }) => {
      await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
      }, theme);
    });

    /** The move scenario, and the auth scenario when the case needs one (`local-owner`). */
    const mock = async (page: Page, move: Scenario, auth?: 'local-owner') => {
      await page.addInitScript(
        (entries) => {
          for (const [key, value] of entries) {
            if (value !== undefined) localStorage.setItem(key, value);
          }
        },
        [
          ['wrapt.mock.move', move],
          ['wrapt.mock.auth', auth],
        ] as [string, string | undefined][],
      );
    };

    /** Signs in as the mock administrator or member and opens Settings > Move Wrapt. */
    const openSection = async (page: Page, person: 'Maya Lind' | 'Tom Becker' = 'Maya Lind') => {
      await page.goto('/settings/move');
      await signInAs(page, person);
      await expect(signInButton(page)).toHaveCount(0);
      await page.waitForLoadState('load');
      await expect(page.getByRole('heading', { level: 2, name: 'Move Wrapt' })).toBeVisible();
    };

    test('local mode: create your account first', async ({ page }) => {
      await mock(page, 'connect', 'local-owner');
      await page.goto('/login');
      await expect(page).not.toHaveURL(/\/login/);
      await page.goto('/settings/move');
      await expect(page.getByText(/Create your account first/)).toBeVisible();
      await show(page, theme, 'local');
    });

    test('connect: paste the setup link', async ({ page }) => {
      await mock(page, 'connect');
      await openSection(page);
      await page.getByRole('radio', { name: 'A server you already set up' }).click();
      await page.getByRole('button', { name: 'Continue' }).click();
      await expect(page.getByLabel('Setup link from the server')).toBeVisible();
      await show(page, theme, 'connect');
    });

    /** "Where should Wrapt go?" and the forms of the choices (OV4g; `mockup/move-server.js`). */
    const choose = async (page: Page, title: string) => {
      await page.getByRole('radio', { name: title }).click();
      await page.getByRole('button', { name: 'Continue' }).click();
    };
    /** A server being set up is remembered across the reload, so its progress opens at once. */
    const remember = async (page: Page) => {
      await page.addInitScript((id) => {
        localStorage.setItem('wrapt.move.server', id);
      }, RESUME_SERVER);
    };

    test('where should Wrapt go: the server files are set up', async ({ page }) => {
      await mock(page, 'connect');
      await openSection(page);
      await expect(page.getByRole('radiogroup', { name: 'Where should Wrapt go?' })).toBeVisible();
      await show(page, theme, 'where');
    });

    test('where should Wrapt go: the server files are not set up', async ({ page }) => {
      await mock(page, 'where-not-set-up');
      await openSection(page);
      await expect(page.getByText('Not available').first()).toBeVisible();
      await show(page, theme, 'where-not-set-up');
    });

    test('where should Wrapt go: on a server, To a computer', async ({ page }) => {
      await mock(page, 'where-server');
      await openSection(page);
      await expect(page.getByRole('radio', { name: 'To a computer' })).toBeVisible();
      await show(page, theme, 'where-server');
    });

    test('digitalocean: the form', async ({ page }) => {
      await mock(page, 'connect');
      await openSection(page);
      await choose(page, 'DigitalOcean');
      await expect(page.getByRole('option', { name: /s-2vcpu-4gb/ })).toBeVisible();
      await page.getByLabel('Domain name').fill('wrapt.northwind.example');
      await show(page, theme, 'digitalocean', true);
    });

    test('digitalocean: no account connected yet', async ({ page }) => {
      await mock(page, 'do-no-account');
      await openSection(page);
      await choose(page, 'DigitalOcean');
      await expect(page.getByRole('button', { name: 'Connect DigitalOcean' })).toBeVisible();
      await show(page, theme, 'digitalocean-connect', true);
    });

    test('creating the server: waiting for the name', async ({ page }) => {
      await mock(page, 'server-dns');
      await remember(page);
      await openSection(page);
      await expect(page.getByRole('heading', { name: 'Creating wrapt-home' })).toBeVisible();
      await expect(page.getByText(/^Not pointing there yet/)).toBeVisible();
      await show(page, theme, 'creating-dns', true);
    });

    test('creating the server: failed, the size is not offered', async ({ page }) => {
      await mock(page, 'server-failed-size');
      await remember(page);
      await openSection(page);
      await expect(
        page.getByText('DigitalOcean does not offer this size in this region.'),
      ).toBeVisible();
      await show(page, theme, 'creating-failed-size', true);
    });

    /** The other states of "Creating the server" (mockup Preview > Server state). */
    for (const [scenario, name, text] of [
      ['server-creating', 'creating', 'DigitalOcean is creating a server named wrapt-home.'],
      ['server-installing', 'installing', 'Docker and Wrapt are installed on it. A few minutes.'],
      ['server-tls', 'tls', 'The server asks for a certificate for wrapt.northwind.example.'],
      [
        'server-failed-fresh',
        'failed-fresh',
        'This server already has a Wrapt with data or an administrator.',
      ],
      ['server-gone', 'gone', 'This server was deleted outside Wrapt'],
    ] as const) {
      test(`creating the server: ${name}`, async ({ page }) => {
        await mock(page, scenario);
        await remember(page);
        await openSection(page);
        await expect(page.getByRole('heading', { name: 'Creating wrapt-home' })).toBeVisible();
        await expect(page.getByText(text, { exact: true })).toBeVisible();
        await show(page, theme, `creating-${name}`, true);
      });
    }

    test('creating the server: ready, Review the move', async ({ page }) => {
      await mock(page, 'server-ready');
      await remember(page);
      await openSection(page);
      await expect(page.getByRole('heading', { name: 'wrapt-home is ready' })).toBeVisible();
      await expect(page.getByRole('button', { name: 'Review the move' })).toBeVisible();
      await show(page, theme, 'creating-ready', true);
    });

    test('aws: waiting for the name to answer', async ({ page }) => {
      await page.addInitScript(() => {
        window.open = () => null;
      });
      await mock(page, 'server-dns');
      await openSection(page);
      await choose(page, 'AWS');
      await page.getByLabel('Domain name').fill('wrapt.northwind.example');
      await page.getByRole('button', { name: 'Open AWS' }).click();
      await expect(page.getByRole('button', { name: 'Open AWS again' })).toBeVisible();
      await show(page, theme, 'aws-waiting', true);
    });

    test('kubernetes: the Helm line', async ({ page }) => {
      await mock(page, 'server-dns');
      await openSection(page);
      await choose(page, 'Kubernetes');
      await page.getByLabel('Domain name').fill('wrapt.northwind.example');
      await page.getByRole('button', { name: 'Create the Helm command' }).click();
      await expect(page.getByRole('button', { name: 'Download the setup file' })).toBeVisible();
      await show(page, theme, 'kubernetes-helm', true);
    });

    test('your own server: on the home network', async ({ page }) => {
      await mock(page, 'server-dns');
      await openSection(page);
      await choose(page, 'Your own server');
      await page.getByRole('radio', { name: 'Home network only' }).click();
      await expect(page.getByText(/Enough for one person on this network/)).toBeVisible();
      await show(page, theme, 'own-server-home', true);
    });

    // ADR-0125 R1: the server answered; the admin types the fingerprint it printed.
    const toFingerprint = async (page: Page) => {
      await mock(page, 'server-answering');
      await openSection(page);
      await choose(page, 'Your own server');
      await page.getByRole('radio', { name: 'Home network only' }).click();
      await page.getByRole('button', { name: 'Create the command' }).click();
      await page.getByRole('button', { name: 'I have run it' }).click();
      await expect(page.getByLabel('Fingerprint')).toBeVisible();
    };

    test('your own server: type the fingerprint the server printed', async ({ page }) => {
      await toFingerprint(page);
      await show(page, theme, 'own-server-fingerprint', true);
    });

    test('your own server: the fingerprint does not match', async ({ page }) => {
      await toFingerprint(page);
      await page.getByLabel('Fingerprint').fill('K7QF-2M9X-HD40');
      await page.getByRole('button', { name: 'Connect' }).click();
      await expect(page.getByText(/does not have that fingerprint/)).toBeVisible();
      await show(page, theme, 'own-server-fingerprint-mismatch', true);
    });

    test('to a computer: waiting for the computer', async ({ page }) => {
      await mock(page, 'await-waiting');
      await openSection(page);
      await expect(page.getByText('Waiting for the computer to connect…')).toBeVisible();
      await show(page, theme, 'to-computer-waiting');
    });

    test('to a computer: the three steps and the code', async ({ page }) => {
      await mock(page, 'where-server');
      await openSection(page);
      await choose(page, 'To a computer');
      await expect(
        page.getByRole('heading', { name: 'Move this Wrapt to a computer' }),
      ).toBeVisible();
      await page.getByLabel('Code from the computer').fill('wsetup_example');
      await show(page, theme, 'to-computer-code');
    });

    test('to a computer: the 15 minutes ran out', async ({ page }) => {
      await mock(page, 'await-expired');
      await openSection(page);
      await expect(page.getByText(/^The 15 minutes ran out before the computer/)).toBeVisible();
      await expect(page.getByRole('button', { name: 'Try again' })).toBeVisible();
      await show(page, theme, 'to-computer-expired');
    });

    test('checks: the runners cannot follow', async ({ page }) => {
      await mock(page, 'checks-runners');
      await openSection(page);
      await expect(page.getByText('Runners cannot follow:')).toBeVisible();
      await show(page, theme, 'checks-runners', true);
    });

    test('checks: a move to a computer', async ({ page }) => {
      await mock(page, 'checks-computer');
      await openSection(page);
      await expect(
        page.getByRole('heading', { name: 'Stops working on a computer' }),
      ).toBeVisible();
      await show(page, theme, 'checks-computer', true);
    });

    /** A paired machine becomes Wrapt's home (OV4g2; mockup `mvsPairedPick`, `mvsPairedCheck`, `mvsInstalling`). */
    const pickMachine = async (page: Page, scenario: Scenario) => {
      await mock(page, scenario);
      await openSection(page);
      await choose(page, 'A paired machine');
      await expect(page.getByRole('region', { name: 'Pick the machine' })).toBeVisible();
    };
    const checkMachine = async (page: Page, scenario: Scenario) => {
      await pickMachine(page, scenario);
      await page.getByRole('radio', { name: 'studio-mini' }).click();
      await page.getByRole('button', { name: 'Continue' }).click();
      await expect(page.getByRole('region', { name: 'Check it' })).toBeVisible();
      await page.getByRole('checkbox', { name: /This is the machine I mean/ }).click();
      await page.getByLabel('Domain name').fill('wrapt.example.com');
    };

    test('paired machine: pick the machine', async ({ page }) => {
      await pickMachine(page, 'paired-pick');
      await page.getByRole('radio', { name: 'studio-mini' }).click();
      await expect(page.getByRole('radio', { name: 'studio-mini' })).toBeChecked();
      await show(page, theme, 'paired-pick', true);
    });

    test('paired machine: no paired machine yet', async ({ page }) => {
      await pickMachine(page, 'paired-none');
      await expect(page.getByText(/No paired machine yet/)).toBeVisible();
      await show(page, theme, 'paired-none', true);
    });

    test('paired machine: check it', async ({ page }) => {
      await checkMachine(page, 'paired-pick');
      await show(page, theme, 'paired-check', true);
    });

    test('paired machine: check it, sign in again', async ({ page }) => {
      await checkMachine(page, 'paired-stepup');
      await page.getByRole('button', { name: 'Install Wrapt on studio-mini' }).click();
      await expect(page.getByText('Sign in again to continue.')).toBeVisible();
      await show(page, theme, 'paired-check-stepup', true);
    });

    for (const [scenario, name, text] of [
      ['paired-installing', 'installing', /^You can leave this page\./],
      ['paired-failed', 'failed', 'Something already uses port 443 on this machine.'],
    ] as const) {
      test(`paired machine: ${name}`, async ({ page }) => {
        await mock(page, scenario);
        await remember(page);
        await openSection(page);
        await expect(page.getByRole('region', { name: 'Installing on studio-mini' })).toBeVisible();
        await expect(page.getByText(text)).toBeVisible();
        await show(page, theme, `paired-${name}`, true);
      });
    }

    test('paired machine: ready, Review the move', async ({ page }) => {
      await mock(page, 'paired-ready');
      await remember(page);
      await openSection(page);
      await expect(page.getByRole('button', { name: 'Review the move' })).toBeVisible();
      await show(page, theme, 'paired-ready', true);
    });

    test('arrived: the reconnect list with one Fix open, and the runners', async ({ page }) => {
      await mock(page, 'arrived');
      await openSection(page);
      await page.getByRole('button', { name: 'Fix Google sign-in' }).click();
      await expect(page.getByRole('button', { name: 'Test' })).toBeVisible();
      await show(page, theme, 'arrived', true);
    });

    test('checks: blocked, with the reason Move now is off', async ({ page }) => {
      await mock(page, 'checks-blocked');
      await openSection(page);
      await expect(page.getByText('Resolve 1 sign-in check and 1 thread first')).toBeVisible();
      await show(page, theme, 'checks-blocked');
    });

    test('checks: clear, Move now enabled', async ({ page }) => {
      await mock(page, 'checks-clear');
      await openSection(page);
      await expect(page.getByRole('button', { name: 'Move now' })).toBeEnabled();
      await show(page, theme, 'checks-clear');
    });

    test('moving: the steps and the upload progress', async ({ page }) => {
      await mock(page, 'moving');
      await openSection(page);
      await expect(page.getByRole('heading', { name: /^Moving to / })).toBeVisible();
      await show(page, theme, 'moving');
    });

    test('failed: Retry and Cancel the move', async ({ page }) => {
      await mock(page, 'failed');
      await openSection(page);
      await expect(page.getByRole('heading', { name: 'The move stopped' })).toBeVisible();
      await show(page, theme, 'failed');
    });

    test('failed, the server could not be reached to release its copy', async ({ page }) => {
      await mock(page, 'failed-offline');
      await openSection(page);
      await expect(page.getByText('wrapt-server move discard')).toBeVisible();
      await show(page, theme, 'failed-offline');
    });

    test('ready: one-time links and Switch', async ({ page }) => {
      await mock(page, 'ready');
      await openSection(page);
      await expect(page.getByRole('heading', { name: 'One-time links' })).toBeVisible();
      await show(page, theme, 'ready');
    });

    test('ready: the Switch confirmation', async ({ page }) => {
      await mock(page, 'ready');
      await openSection(page);
      await page.getByRole('button', { name: 'Switch to the new address' }).click();
      await expect(page.getByRole('dialog', { name: 'Switch to the new address?' })).toBeVisible();
      await show(page, theme, 'switch-dialog');
    });

    test('moving: the Cancel the move confirmation', async ({ page }) => {
      await mock(page, 'moving');
      await openSection(page);
      await page.getByRole('button', { name: 'Cancel the move' }).click();
      await expect(page.getByRole('dialog', { name: 'Cancel the move?' })).toBeVisible();
      await show(page, theme, 'cancel-dialog');
    });

    test('a member is told only an administrator can move Wrapt', async ({ page }) => {
      await mock(page, 'connect');
      await openSection(page, 'Tom Becker');
      await expect(page.getByText('Only an administrator can move Wrapt.')).toBeVisible();
      await show(page, theme, 'member');
    });

    test('the moving banner above the app', async ({ page }) => {
      await mock(page, 'banner');
      // Home's HL4 day in the mocks (`mocks/home-day.ts`): Maya's suggestions and Live now.
      await page.addInitScript(() => {
        localStorage.setItem('wrapt.mock.homeDay', '1');
      });
      await page.goto('/');
      await signInAs(page, 'Maya Lind');
      await expect(signInButton(page)).toHaveCount(0);
      await expect(page.getByText('Wrapt is moving.')).toBeVisible();
      // Home is under the banner: its late parts (the box in Ask mode, the chips and the words'
      // counts) must be in place before the shot.
      await expect(page.getByRole('textbox', { name: 'Ask a question' })).toBeVisible();
      await expect(page.locator('[data-suggestion]')).toHaveCount(4);
      for (const label of ['Needs you', 'Jump back in', 'Live now'])
        await expect(
          page.getByRole('button', { name: new RegExp(`^${label} \\d+$`) }),
        ).toBeVisible();
      await show(page, theme, 'banner');
    });

    for (const scenario of ['moved', 'moved-unconfirmed', 'moved-warning'] as const) {
      test(`wrapt has moved (the old computer): ${scenario}`, async ({ page }) => {
        await mock(page, scenario);
        await page.goto('/');
        await expect(
          page.getByRole('heading', { level: 1, name: 'Wrapt has moved' }),
        ).toBeVisible();
        await show(page, theme, scenario);
      });
    }

    for (const [scenario, name] of [
      ['receiving-waiting', 'receiving-waiting'],
      ['receiving', 'receiving-restoring'],
      ['receiving-keys', 'receiving-keys'],
      ['receiving-ready', 'receiving-ready'],
    ] as const) {
      test(`this Wrapt is receiving a move: ${name}`, async ({ page }) => {
        await mock(page, scenario);
        await page.goto('/');
        await expect(
          page.getByRole('heading', { level: 1, name: 'This Wrapt is receiving a move' }),
        ).toBeVisible();
        // The page polls the status: wait until the step that state marks is the running one.
        const running = {
          'receiving-waiting': 'Waiting for the data',
          'receiving-restoring': 'Restoring',
          'receiving-keys': 'Checking keys',
          'receiving-ready': 'Ready, waiting for the switch',
        }[name];
        await expect(page.getByRole('heading', { name: new RegExp(`^${running}`) })).toBeVisible();
        if (name !== 'receiving-ready') {
          await expect(
            page.locator('li[data-status="running"]').getByRole('heading', {
              name: new RegExp(`^${running}`),
            }),
          ).toBeVisible();
        } else {
          await expect(page.locator('li[data-status="done"]')).toHaveCount(4);
        }
        await show(page, theme, name);
      });
    }
  });
}
