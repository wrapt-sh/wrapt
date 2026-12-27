import { expect, test, type Page } from '@playwright/test';
import { signInAs, signInButton } from './mock-sign-in.ts';

/*
 * The thread header's runner chip on the mock build (ADR-0117, OS4b-3, working rule 6): a thread on
 * a Docker runner with the limits popover open (neutral chip, open egress listed), and a thread on
 * a host-worktree runner running as the server's user (warning chip and the visible file-access
 * sentence). The mock seeds `runner` on TH-4 and TH-6 only (fictional data); the clock is frozen.
 * TH-6 in console mode, seen by its owner, has Chat | Console but no *Connect*: a host runner is
 * the owner's own computer, so SSH is refused there (LC1, D5).
 *
 * Baselines come only from the pinned Linux image (`pnpm visual:docker:update`) or the CI render;
 * none is generated on a developer machine.
 */

async function signIn(page: Page, path: string, theme: 'light' | 'dark', person = 'Maya Lind') {
  await page.clock.setFixedTime(new Date('2026-10-26T10:00:00+01:00'));
  await page.addInitScript((value) => {
    localStorage.setItem('wrapt.theme', value);
  }, theme);
  await page.goto(path);
  await signInAs(page, person);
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

    test('docker runner chip with its limits', async ({ page }) => {
      await signIn(page, '/threads/TH-4', theme);
      await expect(page.getByText('Loading the conversation', { exact: false })).toHaveCount(0);
      await page.getByTitle('Runner and its limits').click();
      const popover = page.getByRole('dialog', { name: 'Runner limits' });
      await expect(popover.getByText('No egress control')).toBeVisible();
      await settle(page);
      await expect(page).toHaveScreenshot(`runner-chip-docker-${theme}.png`);
    });

    test('host runner chip as the server user', async ({ page }) => {
      await signIn(page, '/threads/TH-6', theme);
      await expect(page.getByText('Loading the conversation', { exact: false })).toHaveCount(0);
      // OS5c-3 D2: no row under the header; the chip's tooltip says it.
      await expect(page.getByTitle('Runs as the server’s user with its files.')).toBeVisible();
      await expect(page.getByRole('note')).toHaveCount(0);
      // Owner report 2026-12-19: the frame filled the viewport below its top but not above the
      // inset panel's bottom margin and border, so every thread page scrolled by 9 px.
      expect(
        await page.evaluate(() => document.documentElement.scrollHeight - window.innerHeight),
      ).toBe(0);
      await settle(page);
      await expect(page).toHaveScreenshot(`runner-chip-host-${theme}.png`);
    });

    // On a slow CI machine the browser sometimes paints the strip of the bar below the terminal from
    // an older frame, only in the frame it captures. A real change fails every attempt.
    test.describe('connection lost', () => {
      test.describe.configure({ retries: 2 });

      test('host runner console without Connect', async ({ page }) => {
        // Tom owns TH-6, so only the host runner keeps *Connect* away. The owner opens where the
        // agent is (the chat); his click on Console moves it (OS5c-3 D1).
        await signIn(page, '/threads/TH-6', theme, 'Tom Becker');
        await expect(page.getByText('Loading the conversation', { exact: false })).toHaveCount(0);
        await page
          .getByRole('group', { name: 'View' })
          .getByRole('button', { name: 'Console' })
          .click();
        await expect(
          page.getByRole('group', { name: 'View' }).getByRole('button', { name: 'Console' }),
        ).toHaveAttribute('aria-pressed', 'true');
        await expect(page.getByText('Loading the terminal…')).toHaveCount(0);
        // The mock build has no console server: wait for the connection-lost bar and the terminal's
        // refit above it, as the cloud thread's console case does, so the capture is stable.
        const lost = page.getByText('Console connection lost; the agent keeps working');
        await expect(lost).toBeVisible();
        await expect
          .poll(async () => {
            const term = await page.locator('.xterm').boundingBox();
            const bar = await lost.boundingBox();
            return term !== null && bar !== null && term.y + term.height <= bar.y;
          })
          .toBe(true);
        await expect(page.getByRole('button', { name: 'Connect' })).toHaveCount(0);
        await settle(page);
        // The terminal's own drawing (its cursor) is not part of this baseline.
        await expect(page).toHaveScreenshot(`runner-host-console-${theme}.png`, {
          mask: [page.locator('.xterm')],
        });
      });
    });
  });
}
