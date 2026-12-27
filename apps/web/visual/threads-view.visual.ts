import { expect, test, type Page } from '@playwright/test';
import { liveDot } from './live-dot.ts';
import { signInAs, signInButton } from './mock-sign-in.ts';

/*
 * The Threads screen of TC2 on the mock build (threads-composer plan, working rule 6): the one-row
 * list with its Threads and Done groups, the new-thread composer at `/threads` (TC3), the header
 * with the branch and pull request chips, the follow-up composer's tool row, the filter popover,
 * the permission popover, the changes popover (TC8), the pull request popover with two pull
 * requests (TC9a), and Console mode with Connect and its tabs (OS5c-3); dictation (TC11) with words still being
 * recognised; the model popovers and the Info panel's Agent section (TC4). TC7 adds the
 * subagents: TH-1's list with its subagents nested and the two cards in the chat, the read-only
 * view of one subagent, and TH-4 with a subagent waiting for an approval. TC5 adds *Plan first* on
 * the new-thread composer and the plan card it brings in a thread. OS5c-2 adds an OpenCode thread
 * (TH-12) in its Console and in the chat after it. OS5b-1 adds the new-thread
 * picker on an agent the person cannot use (only Codex connected). Fictional data; the clock is
 * frozen.
 *
 * Baselines come only from the pinned Linux image (`pnpm visual:docker:update`) or the CI render;
 * none is generated on a developer machine.
 */

/**
 * A recognizer that runs on the device (ADR-0127), so the composer shows its microphone. The config
 * removes the browser's own on-device members (it crashes in the bundled headless Chromium); this
 * stands in for a desktop Chrome with the language pack. The started one is `__dictation`.
 */
function installOnDeviceRecognizer() {
  class OnDeviceRecognizer {
    static available() {
      return Promise.resolve('available');
    }
    static install() {
      return Promise.resolve(true);
    }
    // No `#private` field: the transpiled helper would not travel with the serialized script.
    local = false;
    get processLocally() {
      return this.local;
    }
    set processLocally(value: boolean) {
      this.local = value;
    }
    lang = '';
    continuous = false;
    interimResults = false;
    maxAlternatives = 1;
    onresult: ((event: unknown) => void) | null = null;
    onerror: ((event: unknown) => void) | null = null;
    onend: (() => void) | null = null;
    start() {
      (window as unknown as Record<string, unknown>).__dictation = this;
    }
    stop() {
      this.onend?.();
    }
    abort() {
      this.onend?.();
    }
  }
  (window as unknown as Record<string, unknown>).SpeechRecognition = OnDeviceRecognizer;
}

async function signIn(page: Page, path: string, theme: 'light' | 'dark', person = 'Maya Lind') {
  await page.clock.setFixedTime(new Date('2026-10-26T10:00:00+01:00'));
  await page.addInitScript(installOnDeviceRecognizer);
  await page.addInitScript((value) => {
    localStorage.setItem('wrapt.theme', value);
  }, theme);
  await page.goto(path);
  await signInAs(page, person);
  await expect(signInButton(page)).toHaveCount(0);
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
  await page.waitForLoadState('load');
}

const settle = async (page: Page) => {
  await liveDot(page);
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await page.mouse.move(0, 0);
};

const chatReady = async (page: Page) => {
  await expect(page.getByText('Loading the conversation', { exact: false })).toHaveCount(0);
  await expect(page.getByRole('textbox', { name: 'Message Claude Code' })).toBeVisible();
  // The code that shows names and avatars loads on its own; a test may scroll only after it.
  const chat = page.getByRole('region', { name: 'Conversation' });
  await expect(chat.locator('[data-person-avatar="loading"]')).toHaveCount(0);
  await expect(chat.getByText('Loading name')).toHaveCount(0);
};

/**
 * The mock build has no console server: the connection is lost, the bar shows, and the terminal
 * refits above it. Wait for both, so the capture is the same every time.
 */
const consoleReady = async (page: Page) => {
  await expect(page.getByRole('button', { name: 'Connect' })).toBeVisible();
  await expect(page.getByText('Loading the terminal…')).toHaveCount(0);
  const lost = page.getByText('Console connection lost; the agent keeps working');
  await expect(lost).toBeVisible();
  await expect
    .poll(async () => {
      const term = await page.locator('.xterm').boundingBox();
      const bar = await lost.boundingBox();
      return term !== null && bar !== null && term.y + term.height <= bar.y;
    })
    .toBe(true);
  await settle(page);
};

/** The mock console gateway (`wrapt.mock.console`, OS5c-3): one tab, or two shells and a failed setup. */
const withConsoleGateway = async (page: Page, scenario: 'one-tab' | 'tabs') => {
  await page.addInitScript((value) => {
    localStorage.setItem('wrapt.mock.console', value);
  }, scenario);
};

/** The owner's Chat | Console switch: the view changes and the agent is asked to move (OS5c-3 D1). */
const toConsole = async (page: Page) => {
  await page.getByRole('group', { name: 'View' }).getByRole('button', { name: 'Console' }).click();
};

/**
 * A console on the mock gateway: the tab bar with its tabs, the people watching (their avatars come
 * from the people lookup) and the terminal's first screen.
 */
const consoleLive = async (page: Page, tab: string) => {
  await expect(page.getByText('Loading the terminal…')).toHaveCount(0);
  await expect(page.getByRole('tab', { name: tab })).toBeVisible();
  await expect(page.getByText('Console connection lost', { exact: false })).toHaveCount(0);
  const who = page.getByRole('group', { name: 'Watching' });
  await expect(who.locator('[data-avatar]').first()).toBeVisible();
  await expect(who.locator('[data-person-avatar="loading"]')).toHaveCount(0);
  await expect(page.locator('.xterm')).toBeVisible();
  await settle(page);
};

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test('list, header and follow-up composer', async ({ page }) => {
      await signIn(page, '/threads/TH-1', theme);
      await chatReady(page);
      await expect(page.getByRole('button', { name: /^Done/ })).toBeVisible();
      const chip = 'Pull request #412: Checks failed'; // color-check-ignore: a pull request number, not a colour
      await expect(page.getByRole('button', { name: chip })).toBeVisible();
      await expect(page.getByRole('button', { name: /2 files/ })).toBeVisible();
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-chat-${theme}.png`);
    });

    test('dictation with words still being recognised', async ({ page }) => {
      await signIn(page, '/threads/TH-1', theme);
      await chatReady(page);
      const box = page.getByRole('textbox', { name: 'Message Claude Code' });
      await box.fill('Also update the changelog');
      await box.evaluate((el: HTMLTextAreaElement) => {
        el.setSelectionRange(4, 4);
      });
      await page.getByRole('button', { name: 'Dictate' }).click();
      await expect(page.getByRole('button', { name: 'Stop dictation' })).toBeVisible();
      await page.evaluate(() => {
        const rec = (window as unknown as Record<string, unknown>).__dictation as {
          onresult: (event: unknown) => void;
        };
        const result = (transcript: string, isFinal: boolean) =>
          Object.assign([{ transcript }], { isFinal });
        rec.onresult({ results: [result('please', true), result('carefully', false)] });
      });
      await expect(box).toHaveValue('Also please carefully update the changelog');
      await expect(page.locator('[data-interim]')).toHaveText('carefully');
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-dictation-${theme}.png`);
    });

    test('the new-thread composer', async ({ page }) => {
      await signIn(page, '/threads', theme);
      const box = page.getByRole('textbox', { name: 'Message for a new thread' });
      await expect(box).toBeVisible();
      await expect(box).toBeFocused();
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-new-${theme}.png`);
    });

    test('the changes popover', async ({ page }) => {
      await signIn(page, '/threads/TH-1', theme);
      await chatReady(page);
      await page.getByRole('button', { name: /2 files/ }).click();
      await expect(page.getByRole('dialog', { name: 'Uncommitted changes' })).toBeVisible();
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-changes-${theme}.png`);
    });

    test('the subagents nested in the list and their cards in the chat', async ({ page }) => {
      await signIn(page, '/threads/TH-1', theme);
      await chatReady(page);
      const chat = page.getByRole('region', { name: 'Conversation' });
      const explore = chat.getByRole('button', { name: /Find the gate comment renderer/ });
      const general = chat.getByRole('button', { name: /Write golden tests for the 15-row cap/ });
      await expect(explore).toBeVisible();
      await expect(general).toBeVisible();
      await expect(
        page
          .getByRole('navigation', { name: 'Threads' })
          .getByRole('group', { name: /Subagents of Quality Check/ }),
      ).toContainText('Find the gate comment renderer');
      // The page at this point is `threads-chat-*` (the list and the chat both show TH-1's
      // subagents), so it has no screenshot of its own.
      // The finished subagent's card, higher up in the chat.
      await explore.scrollIntoViewIfNeeded();
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-subagent-done-card-${theme}.png`);
    });

    test('the view of one subagent', async ({ page }) => {
      await signIn(page, '/threads/TH-1', theme);
      await chatReady(page);
      await page
        .getByRole('region', { name: 'Conversation' })
        .getByRole('button', { name: /Find the gate comment renderer/ })
        .click();
      await expect(page).toHaveURL(/subagent=toolu_01Qm4xTn8Ls2vRk7YdWc3EaP/);
      await expect(
        page.getByRole('heading', { name: 'Find the gate comment renderer and its tests' }),
      ).toBeVisible();
      await expect(page.getByText('Loading', { exact: false })).toHaveCount(0);
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-subagent-view-${theme}.png`);
    });

    test('a subagent waiting for an approval', async ({ page }) => {
      await signIn(page, '/threads/TH-4', theme);
      await chatReady(page);
      const chat = page.getByRole('region', { name: 'Conversation' });
      await expect(chat.getByRole('group', { name: 'Allow Bash?' })).toBeVisible();
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-subagent-waiting-${theme}.png`);
    });

    test('the new-thread + menu and held files (TC6)', async ({ page }) => {
      await signIn(page, '/threads', theme);
      await expect(page.getByRole('textbox', { name: 'Message for a new thread' })).toBeVisible();
      await page
        .getByTestId('attach-input')
        .setInputFiles([
          { name: 'brief.pdf', mimeType: 'application/pdf', buffer: Buffer.alloc(120_400, 1) },
        ]);
      await expect(
        page.getByRole('list', { name: 'Attached files' }).getByRole('listitem'),
      ).toHaveCount(1);
      await page.getByRole('button', { name: 'Add' }).click();
      await expect(page.getByRole('menuitem', { name: 'Attach files' })).toBeVisible();
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-new-plus-${theme}.png`);
    });

    test('the filter popover', async ({ page }) => {
      await signIn(page, '/threads/TH-1', theme);
      await chatReady(page);
      await page.getByRole('button', { name: 'Filter threads' }).click();
      await expect(page.getByRole('dialog', { name: 'Filter threads' })).toBeVisible();
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-filter-${theme}.png`);
    });

    test('the + menu (TC6)', async ({ page }) => {
      await signIn(page, '/threads/TH-1', theme);
      await chatReady(page);
      await page.getByRole('button', { name: 'Add' }).click();
      await expect(page.getByRole('menuitem', { name: 'Attach files' })).toBeVisible();
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-plus-${theme}.png`);
    });

    test('files attached to the follow-up composer (TC6)', async ({ page }) => {
      await signIn(page, '/threads/TH-1', theme);
      await chatReady(page);
      await page.getByTestId('attach-input').setInputFiles([
        { name: 'screenshot.png', mimeType: 'image/png', buffer: Buffer.alloc(48_213, 1) },
        { name: 'error-log.txt', mimeType: 'text/plain', buffer: Buffer.from('fictional log\n') },
      ]);
      const chips = page.getByRole('list', { name: 'Attached files' });
      await expect(chips.getByRole('listitem')).toHaveCount(2);
      await expect(chips.locator('[data-status="uploading"]')).toHaveCount(0);
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-attachments-${theme}.png`);
    });

    test('the permission popover', async ({ page }) => {
      await signIn(page, '/threads/TH-1', theme);
      await chatReady(page);
      await page.getByRole('button', { name: /Full access/ }).click();
      await expect(page.getByRole('dialog', { name: 'Permission mode' })).toBeVisible();
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-permission-${theme}.png`);
    });

    test('the pull request popover with two pull requests', async ({ page }) => {
      await signIn(page, '/threads/TH-3', theme);
      await expect(page.getByText('Loading the conversation', { exact: false })).toHaveCount(0);
      // The author's name resolves after the conversation; capture it, not its placeholder.
      await expect(page.getByText('Tom Becker', { exact: true }).first()).toBeVisible();
      await page.getByRole('button', { name: 'Pull request #409: Merged' }).click(); // color-check-ignore: a pull request number, not a colour
      const popover = page.getByRole('dialog', { name: 'Pull requests' });
      await expect(popover.getByRole('link', { name: 'Open on GitHub' })).toHaveCount(2);
      await expect(popover.getByText('Merged into staging')).toBeVisible();
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-pr-${theme}.png`);
    });

    test('the model popover of a running thread', async ({ page }) => {
      await signIn(page, '/threads/TH-1', theme);
      await chatReady(page);
      await page.getByTitle('Agent, model and reasoning').click();
      const pop = page.getByRole('dialog', { name: 'Agent, model and reasoning' });
      await expect(pop.getByRole('group', { name: 'Reasoning' })).toBeVisible();
      await expect(pop.getByText('A new model applies from the next message.')).toBeVisible();
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-model-${theme}.png`);
    });

    test('the new-thread model popover', async ({ page }) => {
      await signIn(page, '/threads', theme);
      await expect(page.getByRole('textbox', { name: 'Message for a new thread' })).toBeVisible();
      await page.getByTitle('Agent, model and reasoning').click();
      const pop = page.getByRole('dialog', { name: 'Agent, model and reasoning' });
      await expect(pop.getByRole('switch', { name: 'Fast mode' })).toBeVisible();
      await expect(pop.getByRole('option', { name: /Haiku 5\.5/ })).toBeVisible();
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-new-model-${theme}.png`);
    });

    // OS5b-1: the owner's case, only a ChatGPT account connected. Codex is the default and first;
    // Claude Code's tab says why it cannot be used, with the link to the account pool.
    test('the new-thread model popover on an agent that is not connected', async ({ page }) => {
      await page.addInitScript(() => {
        localStorage.setItem('wrapt.mock.agents', 'codex-only');
      });
      await signIn(page, '/threads', theme);
      await expect(page.getByRole('textbox', { name: 'Message for a new thread' })).toBeVisible();
      await expect(page.getByTitle('Agent, model and reasoning')).toContainText('GPT-6.1-Sol');
      await page.getByTitle('Agent, model and reasoning').click();
      const pop = page.getByRole('dialog', { name: 'Agent, model and reasoning' });
      await pop.getByRole('tab', { name: 'Claude Code' }).click();
      await expect(pop.getByText('Could not load models for Claude Code.')).toBeVisible();
      await expect(pop.getByRole('link', { name: 'Not connected' })).toBeVisible();
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-new-model-not-connected-${theme}.png`);
    });

    // OS5d-1: no API key, and OpenCode has local models on this computer, where the thread runs. Its
    // menu lists them first, then each vendor's models with the key they need.
    test('the new-thread model popover with local models', async ({ page }) => {
      await page.addInitScript(() => {
        localStorage.setItem('wrapt.mock.agents', 'local-models');
      });
      await signIn(page, '/threads', theme);
      await page.getByTitle('Where the thread runs').click();
      await page
        .getByRole('dialog', { name: 'Where the thread runs' })
        .getByRole('button', { name: /Worktree/ })
        .click();
      await page.getByTitle('Agent, model and reasoning').click();
      const pop = page.getByRole('dialog', { name: 'Agent, model and reasoning' });
      await pop.getByRole('tab', { name: 'OpenCode' }).click();
      await expect(pop.getByRole('option').first()).toContainText('On this computer');
      await expect(pop.getByText('No Anthropic API key is connected.').first()).toBeVisible();
      await expect(pop.getByRole('status')).toHaveCount(0);
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-new-model-local-${theme}.png`);
    });

    test('Plan first on the new-thread composer', async ({ page }) => {
      await signIn(page, '/threads', theme);
      const box = page.getByRole('textbox', { name: 'Message for a new thread' });
      await box.fill('Rework the pricing page, but plan it first');
      await page.getByRole('button', { name: 'Add' }).click();
      await page.getByRole('menuitem', { name: 'Plan first' }).click();
      await expect(page.getByRole('button', { name: 'Turn off plan first' })).toBeVisible();
      // The menu again, so the item shows its check.
      await page.getByRole('button', { name: 'Add' }).click();
      await expect(page.getByRole('menuitem', { name: 'Plan first' })).toBeVisible();
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-plan-first-${theme}.png`);
    });

    test('the plan card after a Plan first message', async ({ page }) => {
      // TH-6 is Claude and idle, and Maya collaborates on it: nothing else on it changes.
      await signIn(page, '/threads/TH-6', theme);
      await chatReady(page);
      await page.getByRole('button', { name: 'Add' }).click();
      await page.getByRole('menuitem', { name: 'Plan first' }).click();
      await page
        .getByRole('textbox', { name: 'Message Claude Code' })
        .fill('Plan the fix for the broken links');
      await page.getByRole('button', { name: 'Send' }).click();
      const card = page.getByRole('group', { name: 'Plan' });
      await expect(card.getByText('Start on this plan?')).toBeVisible();
      await expect(card.getByRole('heading', { name: 'Plan' })).toBeVisible();
      await expect(card.getByRole('button', { name: 'Start on this plan' })).toBeVisible();
      // Clicking Send leaves focus on the composer's button until the Stop button replaces it, and
      // the composer's border shows `focus-within`. Release focus so the frame never depends on
      // that race (the baseline is the unfocused composer).
      await page.evaluate(() => {
        if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
      });
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-plan-${theme}.png`);
    });

    test("the Info panel's Agent section", async ({ page }) => {
      await signIn(page, '/threads/TH-1?info=1', theme);
      await chatReady(page);
      const info = page.getByRole('complementary', { name: 'Thread info' });
      await expect(info.getByText('Opus 5.5 · High')).toBeVisible();
      await expect(info.getByText('wrapt-2026.10.18')).toBeVisible();
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-info-${theme}.png`);
    });

    test('the pull request popover with failed checks', async ({ page }) => {
      await signIn(page, '/threads/TH-1', theme);
      await chatReady(page);
      await page.getByRole('button', { name: 'Pull request #412: Checks failed' }).click(); // color-check-ignore: a pull request number, not a colour
      const popover = page.getByRole('dialog', { name: 'Pull request #412' }); // color-check-ignore: a pull request number, not a colour
      await expect(popover.getByText('2 of 9 checks failed')).toBeVisible();
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-pr-failed-${theme}.png`);
    });

    test('the pull request popover when ready to merge', async ({ page }) => {
      await signIn(page, '/threads/TH-6', theme);
      await expect(page.getByText('Loading the conversation', { exact: false })).toHaveCount(0);
      await page
        .getByRole('button', { name: 'Pull request #433: Ready to merge · Checks passed' }) // color-check-ignore: a pull request number, not a colour
        .click();
      const popover = page.getByRole('dialog', { name: 'Pull request #433' }); // color-check-ignore: a pull request number, not a colour
      await expect(popover.getByText('All 9 checks passed')).toBeVisible();
      await settle(page);
      await expect(page).toHaveScreenshot(`threads-pr-ready-${theme}.png`);
    });

    // OS5c-3: the owner's click on Console is the handoff; the console has one tab, the agent's,
    // and no driver row.
    test('Console mode with Connect: one tab', async ({ page }) => {
      await withConsoleGateway(page, 'one-tab');
      await signIn(page, '/threads/TH-1', theme);
      await chatReady(page);
      await toConsole(page);
      await expect(page.getByRole('button', { name: 'Connect' })).toBeVisible();
      await consoleLive(page, 'Claude Code');
      await expect(page.getByRole('tab')).toHaveCount(1);
      // The terminal's own drawing (its cursor) is not part of this baseline.
      await expect(page).toHaveScreenshot(`threads-console-${theme}.png`, {
        mask: [page.locator('.xterm')],
      });
    });

    test('Console tabs: two shells and a failed setup, a shell hovered', async ({ page }) => {
      await withConsoleGateway(page, 'tabs');
      await signIn(page, '/threads/TH-1', theme);
      await chatReady(page);
      await toConsole(page);
      await consoleLive(page, 'Setup failed');
      await page.getByRole('tab', { name: 'Shell 2' }).hover();
      await expect(page.getByLabel('Close Shell 2')).toBeVisible();
      await expect(page).toHaveScreenshot(`threads-console-tabs-${theme}.png`, {
        mask: [page.locator('.xterm')],
      });
    });

    test('Console tabs for a collaborator: read-only', async ({ page }) => {
      await withConsoleGateway(page, 'tabs');
      await signIn(page, '/threads/TH-1?mode=console', theme, 'Tom Becker');
      await expect(page.getByText('Read-only', { exact: true })).toBeVisible();
      await consoleLive(page, 'Setup failed');
      await expect(page.getByRole('button', { name: 'New shell tab' })).toHaveCount(0);
      await expect(page).toHaveScreenshot(`threads-console-read-only-${theme}.png`, {
        mask: [page.locator('.xterm')],
      });
    });

    // On a slow CI machine the browser sometimes paints the strip of the bar below the terminal from
    // an older frame, only in the frame it captures. A real change fails every attempt.
    test.describe('connection lost', () => {
      test.describe.configure({ retries: 2 });

      test('the Console of an OpenCode thread, and what it left in the chat', async ({ page }) => {
        await page.addInitScript(() => {
          localStorage.setItem('wrapt.mock.opencode', 'console');
        });
        await signIn(page, '/threads/TH-12?mode=console', theme);
        await consoleReady(page);
        await expect(page).toHaveScreenshot(`threads-opencode-console-${theme}.png`, {
          mask: [page.locator('.xterm')],
        });
        await page
          .getByRole('group', { name: 'View' })
          .getByRole('button', { name: 'Chat' })
          .click();
        await expect(page.getByText('in console').first()).toBeVisible();
        await settle(page);
        await expect(page).toHaveScreenshot(`threads-opencode-chat-${theme}.png`);
      });
    });
  });
}

test.describe('on a phone', () => {
  test.use({ viewport: { width: 390, height: 844 } });

  test('the new-thread composer step', async ({ page }) => {
    await signIn(page, '/threads?new=1', 'light');
    await expect(page.getByRole('textbox', { name: 'Message for a new thread' })).toBeVisible();
    await expect(page.getByRole('link', { name: 'Back to threads' })).toBeVisible();
    await settle(page);
    await expect(page).toHaveScreenshot('threads-new-phone.png');
  });
});
