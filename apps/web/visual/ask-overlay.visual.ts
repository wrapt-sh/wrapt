import { expect, test, type Page } from '@playwright/test';
import { loaded } from './loaded.ts';
import { signInAs, signInButton } from './mock-sign-in.ts';

/*
 * ⌘J and the ⌘K Ask row (HL7 and E14; PRD-00
 * SHL-FR-147, SHL-FR-16; mockup `lpAskOverlay` and the palette's "Ask: …" row), light and dark on
 * the mock build, as Tom, a member, whose list starts with the mockup's five recent questions
 * (`wrapt.mock.askRecent`):
 * - over a peek (1440x900): the overlay with the peek's task as the pill and the recent questions,
 *   as the mockup's "⌘J, a peek or drawer open";
 * - answered (1440x900): a recent question opened in place, as the mockup's "⌘J, answered";
 * - the palette (1440x900): "Ask: growth" last, after "Search for …";
 * - the phone (390x844): the overlay over the task page.
 * The clock is frozen at 10:00 in Berlin. Baselines come only from the pinned Linux image (`pnpm
 * --filter web visual:docker`).
 */

async function settled(page: Page) {
  await expect(page.locator('[role="status"][aria-label^="Loading"]')).toHaveCount(0);
  await expect(page.getByText('Loading…', { exact: true })).toHaveCount(0);
  await expect(page.locator('[data-person-avatar="loading"]')).toHaveCount(0);
  await loaded(page);
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await page.mouse.move(0, 0);
}

const overlay = (page: Page) => page.getByRole('dialog', { name: 'Ask' });

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test.beforeEach(async ({ page }) => {
      // Freeze Date before any navigation or seed, while timers and requestAnimationFrame still run.
      await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
        localStorage.setItem('wrapt.mock.askRecent', '1');
        localStorage.setItem('wrapt.pwa-hint', '1');
      }, theme);
    });

    async function openAt(page: Page, path: string) {
      await page.goto(path);
      await signInAs(page, 'Tom Becker');
      await expect(signInButton(page)).toHaveCount(0);
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
    }

    /** ⌘J: the overlay with its box focused and the recent questions listed. */
    async function openAsk(page: Page) {
      await page.keyboard.press('ControlOrMeta+j');
      const dialog = overlay(page);
      await expect(dialog.getByRole('textbox', { name: 'Ask a question' })).toBeFocused();
      const recent = dialog.getByRole('region', { name: 'Recent questions' });
      await expect(recent.getByRole('button')).toHaveCount(5);
      return dialog;
    }

    test('over a peek: the peek’s task as the pill, and the recent questions', async ({ page }) => {
      await openAt(page, '/tasks?peek=T-301');
      const peek = page.locator('[data-slot="drawer-content"]');
      await expect(
        peek.getByRole('heading', { name: 'Refresh the workspace invitation flow' }),
      ).toBeVisible();
      await expect(page.locator('#task-board [data-task-key="T-306"]')).toBeVisible();
      const dialog = await openAsk(page);
      await expect(dialog.getByRole('button', { name: 'Remove T-301' })).toBeVisible();
      await expect(dialog.getByText('Refresh the workspace invitation flow')).toBeVisible();
      await expect(
        dialog.getByRole('button', { name: /Summarize AB-14 and propose a decision\s*2 h/ }),
      ).toBeVisible();
      await settled(page);
      await expect(page).toHaveScreenshot(`ask-overlay-peek-${theme}.png`);
    });

    test('answered: a recent question opened in place', async ({ page }) => {
      await openAt(page, '/tasks');
      await expect(page.locator('#task-board [data-task-key="T-306"]')).toBeVisible();
      const dialog = await openAsk(page);
      await dialog.getByRole('button', { name: /Summarize AB-14 and propose a decision/ }).click();
      const answer = dialog.getByRole('region', { name: 'Answer' });
      await expect(answer.getByText(/reaches its planned end date today/)).toBeVisible();
      await expect(answer.locator('[data-ask-sources] [data-ref="M-41"]')).toHaveText(
        'Growth sync',
      );
      await expect(dialog.getByRole('button', { name: 'Remove AB-14' })).toBeVisible();
      await expect(dialog.getByRole('textbox', { name: 'Ask a question' })).toHaveAttribute(
        'placeholder',
        'Ask a follow-up',
      );
      await settled(page);
      await expect(page).toHaveScreenshot(`ask-overlay-answered-${theme}.png`);
    });

    test('the palette: "Ask: …" is the last row', async ({ page }) => {
      await openAt(page, '/tasks');
      await expect(page.locator('#task-board [data-task-key="T-306"]')).toBeVisible();
      await page.keyboard.press('ControlOrMeta+k');
      const palette = page.getByRole('dialog', { name: 'Command palette' });
      await palette.getByRole('combobox', { name: 'Search or run a command' }).fill('growth');
      const row = palette.getByRole('option', { name: /Ask: growth/ });
      await expect(row).toBeVisible();
      await expect(palette.getByRole('option').last()).toHaveText(/Ask: growth/);
      await expect(palette.getByRole('option', { name: /Search for "growth"/ })).toBeVisible();
      await expect(palette.getByRole('option', { name: /Growth sync/ }).first()).toBeVisible();
      // The meeting and note rows are the modules' own (lazy `search` rows); until their code has
      // loaded the palette shows its default row, so wait for each module's mark: the meeting
      // row's moment ("10:00", M-38's chapter) and the note row's section line.
      await expect(palette.getByRole('option', { name: /M-38/ })).toContainText('10:00');
      await expect(
        palette.getByRole('option', { name: /N-2/ }).locator('[data-slot="section"]'),
      ).toBeVisible();
      await settled(page);
      await expect(page).toHaveScreenshot(`ask-palette-row-${theme}.png`);
    });

    test.describe('phone', () => {
      test.use({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true });

      test('the overlay over a task page', async ({ page }) => {
        await openAt(page, '/tasks/T-301');
        await expect(page.getByRole('region', { name: 'Task T-301', exact: true })).toBeVisible();
        // Opened over a page that still loads, the overlay is painted while its size changes, and
        // its Close icon comes out sharper or softer from one run to the next.
        await settled(page);
        const dialog = await openAsk(page);
        await expect(dialog.getByRole('button', { name: 'Remove T-301' })).toBeVisible();
        await expect(dialog.getByText('Refresh the workspace invitation flow')).toBeVisible();
        await settled(page);
        await expect(page).toHaveScreenshot(`ask-overlay-phone-${theme}.png`);
      });
    });
  });
}
