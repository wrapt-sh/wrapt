import { expect, test, type Page } from '@playwright/test';

/**
 * Setup in the desktop app (OV6c, ADR-0130 section 3), light and dark at 1100x760, the size of its
 * window: the pages of `apps/desktop/shell-ui/setup`, built from the same screens as `/setup`, with
 * a stand-in for the app's commands. Run with the strict policy of the page itself.
 */

const CLAUDE = { id: 'claude', found: true, version: '2.1.4' };
const CODEX = { id: 'codex', found: true, version: '0.71.0' };
const OPENCODE = { id: 'opencode', found: true, version: '2.4.6' };
const PLAIN = {
  connected: false,
  imported: [],
  notImported: [],
  failure: null,
  localModels: [] as string[],
};

interface Answers {
  start?: Record<string, unknown>;
  tools?: Record<string, unknown>[];
  state?: Record<string, unknown>;
  connect?: Record<string, unknown>;
  join?: Record<string, unknown>;
  /** A command the app refuses. */
  refused?: string;
}

const step = (id: string, state = 'pending', reason: string | null = null) => ({
  id,
  state,
  reason,
  optional: id !== 'account' && id !== 'finish',
});
const setup = (steps: ReturnType<typeof step>[], finished = false) => ({
  steps,
  loaded: true,
  finished,
});
const STEPS = ['account', 'worktrees', 'ai:claude', 'finish'];

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme, viewport: { width: 1100, height: 760 } });

    const open = async (page: Page, answers: Answers = {}, query = '') => {
      await page.addInitScript(
        (given: Record<string, unknown>) => {
          (window as Window & { __TAURI__?: unknown }).__TAURI__ = {
            core: {
              invoke: (command: string) =>
                given['refused'] === command
                  ? // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors -- what Tauri does
                    Promise.reject('The app could not read this Mac.')
                  : Promise.resolve(given[command] ?? null),
            },
          };
        },
        {
          start_options: {
            platform: 'mac',
            word: 'this Mac',
            local_card: 'set_up',
            local_id: null,
            runner_shown: true,
            runner_exists: false,
            ...answers.start,
          },
          local_setup_options: {
            word: 'this Mac',
            tools: answers.tools ?? [CLAUDE, CODEX, OPENCODE].map((t) => ({ ...PLAIN, ...t })),
          },
          local_server_state: {
            state: 'stopped',
            computer: 'mac',
            setup: null,
            ...answers.state,
          },
          connect_ai_tool: answers.connect,
          join_instance: answers.join,
          refused: answers.refused,
        },
      );
      // Still pictures: a turning spinner only keeps a slow machine busy painting the background.
      await page.emulateMedia({ reducedMotion: 'reduce' });
      await page.goto(`/app/index.html${query}`);
    };
    const title = (page: Page, name: string | RegExp) =>
      expect(page.getByRole('heading', { level: 1, name })).toBeVisible();
    const press = (page: Page, name: string | RegExp) => page.getByRole('button', { name }).click();
    const choose = (page: Page, name: RegExp) => page.getByRole('radio', { name }).click();
    const picture = async (page: Page, name: string) => {
      await page.evaluate(async () => {
        await document.fonts.ready;
      });
      await page.mouse.move(0, 0);
      await expect(page).toHaveScreenshot(`app-setup-${name}-${theme}.png`);
    };
    const toUse = async (page: Page) => {
      await title(page, 'Welcome to Wrapt');
      await choose(page, /Set up a new Wrapt/);
      await press(page, 'Continue');
      await title(page, 'How will you use Wrapt?');
    };
    const toAi = async (page: Page) => {
      await toUse(page);
      await choose(page, /Just me, on this Mac/);
      await press(page, 'Continue');
      await press(page, /^Continue/);
      await title(page, 'Connect your AI accounts');
    };

    test('start, and a Wrapt that is here already', async ({ page }) => {
      await open(page);
      await title(page, 'Welcome to Wrapt');
      await choose(page, /Set up a new Wrapt/);
      await picture(page, 'start');
    });

    test('open the Wrapt on this Mac', async ({ page }) => {
      await open(page, { start: { local_card: 'open', local_id: 'abc' } });
      await title(page, 'Welcome to Wrapt');
      await choose(page, /Open Wrapt on this Mac/);
      await picture(page, 'start-open');
    });

    test('use', async ({ page }) => {
      await open(page);
      await toUse(page);
      await choose(page, /Just me, on this Mac/);
      await picture(page, 'use');
    });

    test('use on Windows, and where Wrapt runs', async ({ page }) => {
      await open(page, {
        start: {
          platform: 'windows',
          word: 'this PC',
          local_card: 'windows_off',
          runner_shown: false,
        },
      });
      await toUse(page);
      await choose(page, /My team/);
      await picture(page, 'use-windows');
      await press(page, 'Continue');
      await title(page, 'Where Wrapt runs');
      await picture(page, 'elsewhere-windows');
    });

    test('a team from a Mac', async ({ page }) => {
      await open(page);
      await toUse(page);
      await choose(page, /My team/);
      await press(page, 'Continue');
      await title(page, 'Where Wrapt runs');
      await picture(page, 'elsewhere');
    });

    test('plugins', async ({ page }) => {
      await open(page);
      await toUse(page);
      await choose(page, /Just me, on this Mac/);
      await press(page, 'Continue');
      await title(page, 'What should Wrapt include?');
      await picture(page, 'plugins');
    });

    test('the AI accounts found here', async ({ page }) => {
      await open(page);
      await toAi(page);
      await picture(page, 'ai');
    });

    // OS5d-1: OpenCode has models on this Mac, so it is ready without a key.
    test('the AI accounts with local models', async ({ page }) => {
      await open(page, {
        tools: [
          { ...PLAIN, ...CLAUDE },
          { ...PLAIN, ...CODEX, found: false, version: null },
          { ...PLAIN, ...OPENCODE, localModels: ['qwen3.8:27b', 'qwen4:35b-a3b', 'qwen4:latest'] },
        ],
      });
      await toAi(page);
      await expect(page.getByText('3 models on this Mac, no key needed')).toBeVisible();
      await picture(page, 'ai-local');
    });

    test('the AI accounts when the app could not look for them', async ({ page }) => {
      await open(page, { refused: 'local_setup_options' });
      await toAi(page);
      await picture(page, 'ai-look-failed');
    });

    test('the AI accounts in every other state', async ({ page }) => {
      await open(page, {
        tools: [
          { ...PLAIN, ...CLAUDE, connected: true, imported: ['Claude Code'] },
          {
            ...PLAIN,
            ...CODEX,
            failure: {
              code: 'no_credential',
              message: 'Codex stopped before it gave Wrapt a login.',
              detail: 'Error: login failed',
            },
          },
          { ...PLAIN, ...OPENCODE, found: false, version: null },
        ],
      });
      await toAi(page);
      await picture(page, 'ai-states');
    });

    for (const [name, state] of [
      [
        'setting-up',
        {
          state: 'ready',
          setup: setup([
            step('account', 'done'),
            step('worktrees', 'running'),
            step('ai:claude'),
            step('finish'),
          ]),
        },
      ],
      [
        'setting-up-no-postgres',
        {
          state: 'failed',
          code: 'postgres_missing',
          setup: setup(STEPS.map((id) => step(id))),
        },
      ],
      [
        'setting-up-step-failed',
        {
          state: 'ready',
          setup: setup([
            step('account', 'done'),
            step('worktrees', 'done'),
            step('ai:claude', 'failed', 'Claude Code did not accept this login.'),
            step('finish'),
          ]),
        },
      ],
      [
        'set-up',
        {
          state: 'ready',
          setup: setup(
            STEPS.map((id) => step(id, 'done')),
            true,
          ),
        },
      ],
    ] as const) {
      test(name, async ({ page }) => {
        await open(page, { state });
        await title(page, /Setting up Wrapt on this Mac|Wrapt is set up on this Mac/);
        await expect(page.locator('[data-step]')).toHaveCount(6);
        await picture(page, name);
      });
    }

    test('joining, and after an invite', async ({ page }) => {
      await open(page, { join: { kind: 'invite', id: 'xyz' } }, '?at=join');
      await title(page, "Join your team's Wrapt");
      await page.getByLabel('Invite link or address').fill('https://work.example/invite');
      await picture(page, 'join');
      await press(page, 'Join');
      await title(page, 'Accept the invite in your browser');
      await picture(page, 'join-invited');
    });

    test('opening', async ({ page }) => {
      await open(page, { state: { state: 'starting', progress: ['starting'] } }, '?at=starting');
      await title(page, 'Opening Wrapt on this Mac');
      await picture(page, 'opening');
    });

    test('updating', async ({ page }) => {
      const progress = ['starting', 'backing_up', 'migrating'];
      await open(page, { state: { state: 'starting', progress } }, '?at=starting');
      await title(page, 'Updating Wrapt');
      await picture(page, 'updating');
    });

    test('could not start', async ({ page }) => {
      await open(
        page,
        { state: { state: 'failed', code: 'port_in_use', port: 7300 } },
        '?at=failed',
      );
      await title(page, 'Wrapt could not start');
      await picture(page, 'failed');
    });
  });
}
