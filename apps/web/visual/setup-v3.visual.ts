import { expect, test, type Page } from '@playwright/test';

/**
 * Setup as approved (OV6a, ADR-0130), light and dark at 1440x900: every question, the list that
 * sets Wrapt up, the first project and Done. They compare with `mockup/` (`onboarding.js`,
 * `#onboarding/v3`).
 *
 * The mock instance is chosen with `localStorage` keys: `wrapt.mock.auth` (`setup-local` for the
 * computer that runs Wrapt, `setup-remote` for a server, `wizard` and `wizard-local` for an admin
 * whose setup was interrupted), `wrapt.mock.preset`, `wrapt.mock.environment` and
 * `wrapt.mock.github` (see `src/mocks/setup-fixtures.ts`). "Bring Wrapt back from a server"
 * (OV4g) is here too; `wrapt.mock.movein` picks its state.
 */

const PASSWORD = 'a-long-example-passphrase';
/** Looks like a login and is none. */
const LOGIN = ['sk-ant', 'oat01', 'a'.repeat(95)].join('-');
const EMAIL = 'maya@wrapt.example';

interface Mock {
  auth: 'setup-local' | 'setup-remote' | 'wizard' | 'wizard-local';
  preset?: 'local' | 'personal' | 'company';
  environment?: 'local-ready' | 'server';
  github?: 'connected';
  movein?: string;
}

async function settled(page: Page) {
  await expect(page.getByRole('status').filter({ hasText: /^(Loading|Reading)/ })).toHaveCount(0);
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await page.mouse.move(0, 0);
}

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test.beforeEach(async ({ page }) => {
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
      }, theme);
    });

    const mock = (page: Page, set: Mock) =>
      page.addInitScript(
        (entries) => {
          for (const [key, value] of entries) {
            localStorage.setItem(key, value);
          }
        },
        Object.entries({ ...set }).map(([key, value]) => [`wrapt.mock.${key}`, value] as const),
      );
    const show = async (page: Page, name: string) => {
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      await settled(page);
      // Review and Done name this server's address, whose port is the test run's own.
      await page.evaluate((host) => {
        const texts = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
        for (let node = texts.nextNode(); node !== null; node = texts.nextNode()) {
          if (node.nodeValue?.includes(host) === true) {
            node.nodeValue = node.nodeValue.replaceAll(host, 'wrapt.example');
          }
        }
      }, new URL(page.url()).host);
      await expect(page).toHaveScreenshot(`setup-v3-${name}-${theme}.png`);
    };
    const title = (page: Page, name: string | RegExp) =>
      expect(page.getByRole('heading', { level: 1, name })).toBeVisible();
    const press = (page: Page, name: string | RegExp) => page.getByRole('button', { name }).click();
    const choose = (page: Page, name: RegExp) => page.getByRole('radio', { name }).click();

    const start = async (page: Page, set: Mock) => {
      await mock(page, set);
      await page.goto('/setup');
      await title(page, 'Welcome to Wrapt');
    };
    /** A new server, up to "How will you use Wrapt?". */
    const toUse = async (page: Page) => {
      await start(page, { auth: 'setup-remote', environment: 'server' });
      await choose(page, /Set up a new Wrapt/);
      await press(page, 'Continue');
      await title(page, 'Enter the setup code');
      await page.getByRole('textbox', { name: 'Setup code' }).fill('wsetup_mock');
      await press(page, 'Continue');
      await title(page, 'How will you use Wrapt?');
    };
    const toAi = async (page: Page, use: RegExp) => {
      await toUse(page);
      await choose(page, use);
      await press(page, 'Continue');
      await title(page, 'What should Wrapt include?');
      await press(page, /^Continue/);
      await title(page, 'Connect your AI accounts');
    };
    const account = async (page: Page, team: boolean) => {
      await title(page, 'Create your account');
      await page.getByLabel('Your name').fill('Maya Lind');
      await page.getByLabel('Email').fill(EMAIL);
      await page.getByLabel('Password', { exact: true }).fill(PASSWORD);
      if (team) await page.getByLabel('Team name').fill('Northwind');
    };
    /** An admin whose setup was interrupted, signed in. */
    const resume = async (page: Page, set: Omit<Mock, 'auth'>) => {
      await mock(page, { auth: 'wizard', ...set });
      await page.goto('/login');
      await page.getByLabel('Email').fill(EMAIL);
      await page.getByLabel('Password').fill(PASSWORD);
      await press(page, /^Sign in$/);
      await expect(page).toHaveURL(/\/setup$/);
      await title(page, 'What should Wrapt include?');
    };
    /** The same, through the list to the first project. */
    const toProject = async (page: Page, set: Omit<Mock, 'auth'>) => {
      await resume(page, set);
      await press(page, /^Continue/);
      await title(page, 'Connect your AI accounts');
      await choose(page, /Pooled seats/);
      await page.getByRole('checkbox').check();
      await press(page, 'Continue');
      await title(page, 'Sign-in and people');
      await press(page, 'Continue');
      await press(page, 'Set up Wrapt');
      await title(page, /^Wrapt is set up on/);
      await press(page, 'Continue');
      await title(page, 'Your first project');
    };

    test('start', async ({ page }) => {
      await start(page, { auth: 'setup-local' });
      await choose(page, /Set up a new Wrapt/);
      await show(page, 'start');
    });

    test('join', async ({ page }) => {
      await start(page, { auth: 'setup-local' });
      await choose(page, /Join your team/);
      await press(page, 'Continue');
      await page.getByLabel('Invite link or address').fill('https://wrapt.northwind.example');
      await show(page, 'join');
    });

    test('setup code', async ({ page }) => {
      await start(page, { auth: 'setup-remote', environment: 'server' });
      await choose(page, /Set up a new Wrapt/);
      await press(page, 'Continue');
      await title(page, 'Enter the setup code');
      await show(page, 'code');
    });

    test('just me, on this computer: to the end of the list', async ({ page }) => {
      await start(page, { auth: 'setup-local', environment: 'local-ready' });
      await choose(page, /Set up a new Wrapt/);
      await press(page, 'Continue');
      await choose(page, /Just me, on this/);
      await show(page, 'use-solo');
      await press(page, 'Continue');
      await title(page, 'What should Wrapt include?');
      await show(page, 'plugins-solo');
      await press(page, /^Continue/);
      await title(page, 'Connect your AI accounts');
      await page.getByLabel('Claude Code login').fill(LOGIN);
      await press(page, 'Add Claude Code');
      await show(page, 'ai-solo');
      await press(page, 'Set up Wrapt');
      await title(page, /^Wrapt is set up on this/);
      await show(page, 'setup-solo');
    });

    test('always on, opened on this computer', async ({ page }) => {
      await start(page, { auth: 'setup-local', environment: 'local-ready' });
      await choose(page, /Set up a new Wrapt/);
      await press(page, 'Continue');
      await choose(page, /always on/);
      await press(page, 'Continue');
      await title(page, 'Where Wrapt runs');
      await show(page, 'elsewhere');
    });

    test('a team: every question, then the list with its links', async ({ page }) => {
      await toUse(page);
      await choose(page, /My team/);
      await show(page, 'use-team');
      await press(page, 'Continue');
      await title(page, 'What should Wrapt include?');
      await choose(page, /Full/);
      await show(page, 'plugins-full');
      await choose(page, /Basic/);
      await press(page, /^Continue/);
      await title(page, 'Connect your AI accounts');
      await page.getByLabel('Claude Code login').fill(LOGIN);
      await press(page, 'Add Claude Code');
      await choose(page, /Company account/);
      await show(page, 'ai-team');
      await press(page, 'Continue');
      await account(page, true);
      await show(page, 'account');
      await press(page, 'Continue');
      await title(page, 'Sign-in and people');
      await page
        .getByLabel('Emails, one per line')
        .fill('lena.brandt@wrapt.example\nomar.said@wrapt.example');
      await show(page, 'people');
      await press(page, 'Continue');
      await title(page, 'Ready to set up');
      await show(page, 'review');
      await press(page, 'Set up Wrapt');
      await title(page, /^Wrapt is set up on/);
      const links = page.getByRole('region', { name: 'Invite links' });
      await expect(links).toBeVisible();
      // The mock makes a new token on every run: the picture shows a fixed one.
      await links.locator('.mono').evaluateAll((all) => {
        for (const link of all) {
          link.textContent = link.textContent.replace(/#.*$/, `#hrn_inv_${'0'.repeat(48)}`);
        }
      });
      await show(page, 'setup-team');
    });

    test('how to get a login', async ({ page }) => {
      await toAi(page, /always on/);
      await press(page, 'How to get the token');
      await expect(page.getByRole('dialog')).toBeVisible();
      await show(page, 'keys');
    });

    test('an interrupted setup on this computer asks about folders', async ({ page }) => {
      await mock(page, { auth: 'wizard-local', preset: 'local', environment: 'local-ready' });
      await page.goto('/login');
      await expect(page).toHaveURL(/\/setup$/);
      await title(page, 'Where should agents work?');
      await show(page, 'agents');
    });

    test('first project and Done', async ({ page }) => {
      await toProject(page, { preset: 'company', environment: 'server', github: 'connected' });
      await expect(page.getByRole('button', { name: /wrapt-example\/api/ })).toBeVisible();
      await page.getByRole('button', { name: /wrapt-example\/api/ }).click();
      await expect(page.getByRole('button', { name: 'Continue with 1 repository' })).toBeVisible();
      await show(page, 'project-github');
      await press(page, /^Continue/);
      await title(page, 'Wrapt is ready');
      await show(page, 'done-team');
    });

    test('first project without GitHub', async ({ page }) => {
      await toProject(page, { preset: 'company', environment: 'server' });
      await expect(page.getByRole('button', { name: 'Connect GitHub' })).toBeVisible();
      await show(page, 'project');
    });

    test.describe('bring Wrapt back', () => {
      const open = async (page: Page, movein?: string) => {
        await start(page, {
          auth: 'setup-local',
          environment: 'local-ready',
          ...(movein === undefined ? {} : { movein }),
        });
        await press(page, 'Bring Wrapt back from a server');
      };
      const address = async (page: Page) => {
        await page.getByLabel('Server address').fill('https://wrapt.northwind.example');
      };

      test('the address', async ({ page }) => {
        await open(page);
        await title(page, 'Bring Wrapt back from a server');
        await address(page);
        await show(page, 'bring-address');
      });

      test('the code', async ({ page }) => {
        await open(page);
        await address(page);
        await press(page, 'Continue');
        await title(page, 'Enter this code on the server');
        await show(page, 'bring-code');
      });

      test('receiving', async ({ page }) => {
        await open(page, 'resume-receiving');
        await title(page, 'Receiving Wrapt');
        await show(page, 'bring-receiving');
      });

      test('ready to switch', async ({ page }) => {
        await open(page, 'resume-ready');
        await title(page, 'Ready to switch');
        await show(page, 'bring-ready');
      });
    });
  });
}
