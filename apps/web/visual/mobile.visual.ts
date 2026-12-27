import { expect, test, type Page } from '@playwright/test';
import { signInAs, signInButton } from './mock-sign-in.ts';

/*
 * The phone layout (OS3e): 390x844 with touch, light and dark. Baselines come from CI's pinned
 * Linux image (UI4 D39); none is generated on a developer machine. The viewport is captured, not
 * the full page: on a phone the panel is the scroll container and the tab bar is fixed to the
 * viewport.
 */
test.use({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true });

async function settled(page: Page) {
  await expect(page.locator('[role="status"][aria-label^="Loading"]')).toHaveCount(0);
  await expect(page.getByText('Loading…', { exact: true })).toHaveCount(0);
  await expect(page.getByText('Loading count…', { exact: true })).toHaveCount(0);
  // Each avatar is a neutral placeholder until its person resolves (as in tasks.visual.ts); wait for
  // the loading ones only, since a screen may keep an "unknown" placeholder on purpose.
  await expect(page.locator('[data-person-avatar="loading"]')).toHaveCount(0);
  // The Threads tab's live dot comes from a lazy slot plus a counts request, so it can land after
  // the screen itself: wait for it (the seed always has a running thread) before the shot.
  await expect(
    page.getByRole('navigation', { name: 'Primary' }).getByRole('img', {
      name: 'Agent threads running',
    }),
  ).toBeVisible();
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  // The page itself never scrolls sideways on a phone.
  const overflow = await page.evaluate(
    () => document.documentElement.scrollWidth - document.documentElement.clientWidth,
  );
  expect(overflow).toBeLessThanOrEqual(0);
}

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    /**
     * Home's day in the mocks: Maya's suggestions and Live now (HL4, `mocks/home-day.ts`) and her
     * recent items for Jump back in (HL5, `mocks/visits.ts`).
     */
    async function homeDay(page: Page) {
      await page.addInitScript(() => {
        localStorage.setItem('wrapt.mock.homeDay', '1');
      });
    }

    async function openAt(page: Page, path: string) {
      // Freeze Date before any navigation/seed, while timers and requestAnimationFrame still run.
      await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
        // The install hint is a first-visit bar; dismissed so it is not in every screen.
        localStorage.setItem('wrapt.pwa-hint', '1');
      }, theme);
      await page.goto(path);
      await signInAs(page, 'Maya Lind');
      await expect(signInButton(page)).toHaveCount(0);
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      await expect(page.getByRole('navigation', { name: 'Primary' })).toBeVisible();
    }

    async function shot(page: Page, name: string) {
      await settled(page);
      await page.mouse.move(0, 0);
      await compare(page, name);
    }

    /** A shot of an open dialog: it hides the app behind it, so the test settles the app first. */
    async function compare(page: Page, name: string) {
      await expect(page).toHaveScreenshot(`${name}-${theme}.png`);
    }

    /** Home's words have their counts: the reads behind them have answered. */
    async function homeSettled(page: Page) {
      await expect(page.getByRole('textbox', { name: 'Ask a question' })).toBeVisible();
      await expect(page.locator('[data-home-box] [role="status"]')).toHaveCount(0);
      for (const label of ['Needs you', 'Jump back in', 'Live now'])
        await expect(
          page.getByRole('button', { name: new RegExp(`^${label} \\d+$`) }),
        ).toBeVisible();
      // HL4: the suggestions arrive late and move what is below them: wait for them.
      await expect(page.locator('[data-suggestion]')).toHaveCount(4);
    }

    test('home', async ({ page }) => {
      await homeDay(page);
      await openAt(page, '/');
      // Focus (plan HF1): the greeting, the box, the chips and the words, every list closed.
      await homeSettled(page);
      // The glow adds no scrolling to main, the phone's scroll container.
      const overflow = await page
        .locator('main')
        .evaluate((main) => [
          main.scrollWidth - main.clientWidth,
          main.scrollHeight - main.clientHeight,
        ]);
      expect(overflow).toEqual([0, 0]);
      await shot(page, 'home');
    });

    test('home, Needs you open', async ({ page }) => {
      await homeDay(page);
      await openAt(page, '/');
      await homeSettled(page);
      // A phone keeps the order: a row keeps two lines, its action goes under it.
      await page.getByRole('button', { name: /^Needs you/ }).tap();
      const list = page.getByRole('region', { name: 'Needs you' });
      await expect(list.getByRole('listitem')).toHaveCount(5);
      await shot(page, 'home-needs');
    });

    test('inbox', async ({ page }) => {
      await openAt(page, '/inbox');
      await shot(page, 'inbox');
    });

    test('tasks board', async ({ page }) => {
      await openAt(page, '/tasks');
      await expect(page.locator('#task-board [data-task-key="T-306"]')).toBeVisible();
      await expect(page.locator('#task-board [data-slot="kanban-column"]')).toHaveCount(5);
      await shot(page, 'tasks-board');
    });

    test('task page', async ({ page }) => {
      await openAt(page, '/tasks/T-301');
      await expect(page.getByRole('region', { name: 'Task T-301', exact: true })).toBeVisible();
      await expect(page.locator('[data-person-avatar]')).toHaveCount(0);
      await shot(page, 'task-page');
    });

    test('notes page', async ({ page }) => {
      await openAt(page, '/notes/N-4');
      await expect(page.getByRole('textbox', { name: 'Page title' })).toBeVisible();
      await shot(page, 'notes-page');
    });

    test('notes share dialog', async ({ page }) => {
      await page.addInitScript(() => {
        localStorage.setItem('wrapt.mock.notesDay', '1');
      });
      await openAt(page, '/notes/N-16');
      const access = page.getByRole('button', { name: 'Shared with 2', exact: true });
      await expect(access).toBeVisible();
      await settled(page);
      await access.tap();
      const people = page.getByRole('list', { name: 'People with access' });
      await expect(people.getByRole('listitem')).toHaveText([/Maya Lind/, /Ines/, /Tom Becker/]);
      await expect(page.getByRole('combobox', { name: 'Person' })).toBeVisible();
      await compare(page, 'notes-share');
    });

    test('threads list', async ({ page }) => {
      await openAt(page, '/threads');
      await expect(page.locator('[data-slot="threads-frame"][data-step="list"]')).toBeVisible();
      await expect(page.getByRole('link', { name: /Quality Check/ }).first()).toBeVisible();
      await shot(page, 'threads-list');
    });

    test('threads chat', async ({ page }) => {
      await openAt(page, '/threads/TH-1');
      await expect(page.locator('[data-slot="threads-frame"][data-step="chat"]')).toBeVisible();
      await expect(page.getByRole('link', { name: 'Back to threads' })).toBeVisible();
      // The conversation loads after the frame: wait until its placeholder is gone.
      await expect(page.getByText('Loading the conversation', { exact: false })).toHaveCount(0);
      await shot(page, 'threads-chat');
    });

    test('crm companies', async ({ page }) => {
      await openAt(page, '/crm/companies');
      await expect(page.getByText('Kestrel Robotics').first()).toBeVisible();
      await shot(page, 'crm-companies');
    });

    test('boards list', async ({ page }) => {
      await openAt(page, '/boards');
      await expect(page.getByText('Sprint 41 retro').first()).toBeVisible();
      await shot(page, 'boards-list');
    });

    test('board', async ({ page }) => {
      await openAt(page, '/boards/B-7');
      await expect(page.getByText('View only on phone')).toBeVisible();
      await expect(page.getByText('Releases were calm')).toBeVisible();
      await expect(page.getByRole('toolbar', { name: 'Tools' })).toHaveCount(0);
      await shot(page, 'board');
    });

    test('more sheet', async ({ page }) => {
      await homeDay(page);
      await openAt(page, '/');
      // Home shows above the sheet: its late parts must be in place first.
      await homeSettled(page);
      await page.getByRole('button', { name: 'More' }).tap();
      await expect(page.getByRole('dialog')).toBeVisible();
      await shot(page, 'more-sheet');
    });
  });
}
