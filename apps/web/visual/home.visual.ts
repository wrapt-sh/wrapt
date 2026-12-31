import { expect, test, type Page } from '@playwright/test';
import { liveDot } from './live-dot.ts';
import { loaded } from './loaded.ts';
import { signInAs, signInButton } from './mock-sign-in.ts';

/*
 * Home as Focus (HF1; PRD-00 §5.5a, SHL-FR-140 to
 * -146; mockup `vHome`, `mockup/home.css`), light and dark at 1440x900 on the mock build:
 * - filled: Maya, an administrator, with the box in its default Ask mode, four suggestion chips and
 *   the words at the bottom (Needs you, Jump back in, Live now, Finish setting up), every list
 *   closed; then each list open from its word;
 * - filled, with pills: the same, switched to Start a thread, with a reference in the box; then the
 *   box's + Context menu and its Model menu open (the box's menus, `lp-pop`);
 * - empty: Ines, a member with nothing in her Inbox, no suggestion and nothing opened;
 * - ask running / ask answered (HL6): Tom, a member, asks the sample question; the running turn is
 *   held at its last step (`wrapt.mock.ask` = `hold`);
 * - guest: Gwen, whose project binds repos, so there is no box, no suggestion (THR-FR-142) and no
 *   Jump back in: Needs you leads, open under the greeting;
 * - archived: Orchard's Home under the archived banner, read only.
 * The clock is frozen at 10:00 in Berlin: "Good morning". Baselines come only from the pinned Linux
 * image (`pnpm --filter web visual:docker`).
 */

/** A word of the row at the bottom, by the start of its name (the count follows). */
const word = (page: Page, label: string) =>
  page.getByRole('button', { name: new RegExp(`^${label}(\\s|$)`) });

/** Every word has its count: the reads behind them have answered. */
async function wordsSettled(page: Page, words: readonly string[]) {
  for (const label of words) {
    await expect(word(page, label)).toHaveAccessibleName(new RegExp(`^${label} \\d+( of \\d+)?$`));
  }
}

async function settled(page: Page, { guest = false } = {}) {
  // A guest has no Threads in the navigation, so no live dot either.
  if (!guest) await liveDot(page);
  await expect(page.locator('[role="status"][aria-label^="Loading"]')).toHaveCount(0);
  await expect(page.getByRole('status').filter({ hasText: /^Loading/ })).toHaveCount(0);
  await expect(page.getByText('Loading…', { exact: true })).toHaveCount(0);
  await expect(page.locator('[data-person-avatar="loading"]')).toHaveCount(0);
  await expect(page.locator('[data-home-box] [role="status"]')).toHaveCount(0);
  await loaded(page);
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  await page.mouse.move(0, 0);
}

/** Maya's words in the mocks, all with their counts. */
const MAYA_WORDS = ['Needs you', 'Jump back in', 'Live now', 'Finish setting up'] as const;

for (const theme of ['light', 'dark'] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });

    test.beforeEach(async ({ page }) => {
      // Freeze Date before any navigation or seed, while timers and requestAnimationFrame still run.
      await page.clock.setFixedTime(new Date('2026-10-20T10:00:00+02:00'));
      await page.addInitScript((value) => {
        localStorage.setItem('wrapt.theme', value);
        // Home's day in the mocks: Maya's suggestions and Live now (HL4, `mocks/home-day.ts`) and
        // her recent items for Jump back in (HL5, `mocks/visits.ts`).
        localStorage.setItem('wrapt.mock.homeDay', '1');
      }, theme);
    });

    async function openAs(page: Page, person: string) {
      await page.goto('/');
      await signInAs(page, person);
      await expect(signInButton(page)).toHaveCount(0);
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      await expect(word(page, 'Needs you')).toBeVisible();
    }

    /** Maya's Home with everything loaded: the box, the four chips and the words with counts. */
    async function mayaSettled(page: Page) {
      await expect(
        page.getByRole('heading', { level: 2, name: 'Good morning, Maya' }),
      ).toBeVisible();
      // The suggestions: Tasks, A/B Tests (an Ask chip, HL6), CRM and Threads.
      await expect(page.locator('[data-suggestion]')).toHaveCount(4);
      await wordsSettled(page, MAYA_WORDS);
      await settled(page);
    }

    test('filled: an administrator with the box, the chips and the words, lists closed', async ({
      page,
    }) => {
      await openAs(page, 'Maya Lind');
      const box = page.getByRole('region', { name: 'Ask', exact: true });
      await expect(box.getByRole('textbox', { name: 'Ask a question' })).toBeVisible();
      await expect(box.getByRole('group', { name: 'Mode' })).toBeVisible();
      await expect(page.locator('[data-suggestion="ab:AB-14"]')).toBeVisible();
      await mayaSettled(page);
      for (const label of MAYA_WORDS)
        await expect(word(page, label)).toHaveAttribute('aria-expanded', 'false');
      await expect(page).toHaveScreenshot(`home-filled-${theme}.png`);
    });

    test('Needs you open: five rows, Show more and the Inbox link', async ({ page }) => {
      await openAs(page, 'Maya Lind');
      await mayaSettled(page);
      await word(page, 'Needs you').click();
      const list = page.getByRole('region', { name: 'Needs you' });
      await expect(list.getByRole('listitem')).toHaveCount(5);
      await expect(list.getByRole('button', { name: /^Show \d+ more$/ })).toBeVisible();
      await expect(list.getByRole('link', { name: /^Inbox/ })).toBeVisible();
      // The chips step aside while a list is open (mockup `lpRender`).
      await expect(page.locator('[data-suggestion]')).toHaveCount(0);
      await settled(page);
      await expect(page).toHaveScreenshot(`home-needs-${theme}.png`);
    });

    test('Jump back in open: the five items she opened last', async ({ page }) => {
      await openAs(page, 'Maya Lind');
      await mayaSettled(page);
      await word(page, 'Jump back in').click();
      // A note an hour ago, a thread and a meeting that morning, a board and a company the day before.
      const jump = page.getByRole('region', { name: 'Jump back in' });
      await expect(jump.getByRole('link')).toHaveCount(5);
      await expect(jump.getByRole('link').first()).toContainText(/N-4.*1 h/);
      await expect(jump.getByRole('link').last()).toContainText(/Larkspur Bank.*yesterday/);
      await settled(page);
      await expect(page).toHaveScreenshot(`home-jump-${theme}.png`);
    });

    test('Live now open: the agent threads, a loop at work and two A/B tests', async ({ page }) => {
      await openAs(page, 'Maya Lind');
      await mayaSettled(page);
      await word(page, 'Live now').click();
      const live = page.getByRole('region', { name: 'Live now' });
      await expect(live.getByRole('listitem')).toHaveCount(4);
      await settled(page);
      await expect(page).toHaveScreenshot(`home-live-${theme}.png`);
    });

    test('Finish setting up open: the steps left', async ({ page }) => {
      await openAs(page, 'Maya Lind');
      await mayaSettled(page);
      await word(page, 'Finish setting up').click();
      const setup = page.getByRole('region', { name: 'Finish setting up' });
      await expect(setup.getByRole('listitem').first()).toBeVisible();
      await settled(page);
      await expect(page).toHaveScreenshot(`home-setup-${theme}.png`);
    });

    async function withPills(page: Page) {
      await openAs(page, 'Maya Lind');
      await mayaSettled(page);
      await page
        .getByRole('region', { name: 'Ask', exact: true })
        .getByRole('group', { name: 'Mode' })
        .getByRole('button', { name: 'Start a thread' })
        .click();
      const box = page.getByRole('region', { name: 'Start a thread' });
      const input = box.getByRole('textbox', { name: 'Describe the work' });
      await input.fill('Turn the action items into tasks, with owners and due dates. [[growth');
      await page
        .getByRole('listbox', { name: 'References' })
        .getByRole('option', { name: /M-41/ })
        .click();
      await expect(box.getByText('M-41')).toBeVisible();
      await expect(box.getByTitle('Agent, model and reasoning')).toContainText('Opus 5.5');
      await expect(box.getByTitle('Permission mode')).toBeVisible();
      return box;
    }

    test('filled, with pills in the box', async ({ page }) => {
      await withPills(page);
      await settled(page);
      await expect(page).toHaveScreenshot(`home-pills-${theme}.png`);
    });

    test('the box’s + Context menu open', async ({ page }) => {
      const box = await withPills(page);
      await box.getByRole('button', { name: 'Context' }).click();
      const menu = page.locator('[data-slot="popover-content"].lp-pop.lp-ctxp');
      await expect(menu).toBeVisible();
      await menu.getByRole('textbox', { name: 'Search for context' }).fill('growth');
      await expect(menu.getByRole('button', { name: /M-41/ })).toBeVisible();
      await settled(page);
      await expect(page).toHaveScreenshot(`home-context-${theme}.png`);
    });

    test('the box’s Model menu open', async ({ page }) => {
      const box = await withPills(page);
      await box.getByTitle('Agent, model and reasoning').click();
      const menu = page.locator('[data-slot="popover-content"].lp-pop');
      await expect(menu).toBeVisible();
      await expect(menu.getByText('Opus 5.5').first()).toBeVisible();
      await settled(page);
      await expect(page).toHaveScreenshot(`home-model-${theme}.png`);
    });

    test('empty: a member with nothing to do', async ({ page }) => {
      await openAs(page, 'Ines Moreau');
      await expect(
        page.getByRole('heading', { level: 2, name: 'Good morning, Ines' }),
      ).toBeVisible();
      await expect(page.getByRole('textbox', { name: 'Ask a question' })).toBeVisible();
      await wordsSettled(page, ['Needs you', 'Jump back in', 'Live now']);
      await expect(word(page, 'Needs you')).toHaveAccessibleName('Needs you 0');
      await settled(page);
      await expect(page).toHaveScreenshot(`home-empty-${theme}.png`);
      await word(page, 'Needs you').click();
      await expect(
        page.getByRole('region', { name: 'Needs you' }).getByText('Nothing needs you.'),
      ).toBeVisible();
      await settled(page);
      await expect(page).toHaveScreenshot(`home-empty-needs-${theme}.png`);
    });

    const question = 'Summarize AB-14 and propose a decision';

    test('ask running: a member asks and the answer is on its last step', async ({ page }) => {
      await page.addInitScript(() => {
        localStorage.setItem('wrapt.mock.ask', 'hold');
      });
      await openAs(page, 'Tom Becker');
      await page.getByRole('textbox', { name: 'Ask a question' }).fill(question);
      await page.getByRole('button', { name: 'Send', exact: true }).click();
      const answer = page.getByRole('region', { name: 'Answer' });
      await expect(answer.getByText('Reading M-41')).toBeVisible();
      await expect(answer.getByRole('button', { name: 'Stop' })).toBeVisible();
      // The suggestions arrive late and move what is below them.
      await expect(page.locator('[data-suggestion]')).toHaveCount(4);
      await wordsSettled(page, ['Needs you', 'Jump back in', 'Live now']);
      await settled(page);
      await expect(page).toHaveScreenshot(`home-ask-running-${theme}.png`);
    });

    test('ask answered: the answer, its sources and the AI label', async ({ page }) => {
      await openAs(page, 'Tom Becker');
      await page.getByRole('textbox', { name: 'Ask a question' }).fill(question);
      await page.getByRole('button', { name: 'Send', exact: true }).click();
      const answer = page.getByRole('region', { name: 'Answer' });
      await expect(answer.getByText(/reaches its planned end date today/)).toBeVisible();
      await expect(answer.getByText('Sources')).toBeVisible();
      // The chips have their titles (the mockup's chip: the meeting by title, inline and in Sources).
      const sources = answer.locator('[data-ask-sources]');
      await expect(sources.locator('[data-ref="AB-14"]')).toContainText(
        'Pricing page: annual billing as the default',
      );
      await expect(sources.locator('[data-ref="M-41"]')).toHaveText('Growth sync');
      await expect(answer.locator('[data-ask-answer] [data-ref="M-41"]')).toHaveText('Growth sync');
      // The label's time is in the person's own time zone (Tom's is not Berlin): 10:00 in Berlin.
      await expect(answer.getByText(/^Claude Opus 5\.5 · shell\.ask v1 · 04:00$/)).toBeVisible();
      await expect(page.locator('[data-suggestion]')).toHaveCount(4);
      await wordsSettled(page, ['Needs you', 'Jump back in', 'Live now']);
      await settled(page);
      await expect(page).toHaveScreenshot(`home-ask-answered-${theme}.png`);
    });

    test('guest: no box, Needs you leads, open under the greeting', async ({ page }) => {
      await openAs(page, 'Gwen Hart');
      await expect(
        page.getByRole('heading', { level: 2, name: /^Good morning, Gwen$/ }),
      ).toBeVisible();
      await expect(page.getByRole('region', { name: 'Needs you' })).toBeVisible();
      await wordsSettled(page, ['Needs you', 'Live now']);
      await settled(page, { guest: true });
      await expect(page.getByRole('textbox', { name: 'Describe the work' })).toHaveCount(0);
      await expect(word(page, 'Finish setting up')).toHaveCount(0);
      await expect(word(page, 'Jump back in')).toHaveCount(0);
      await expect(page).toHaveScreenshot(`home-guest-${theme}.png`);
    });

    test('archived: Orchard’s Home under the banner, read only', async ({ page }) => {
      // The mockup's four projects, Orchard archived (`mocks/projects.ts`, as projects.visual.ts).
      await page.addInitScript(() => {
        localStorage.setItem('wrapt.mock.projects', 'mockup');
      });
      await page.goto('/');
      await signInAs(page, 'Maya Lind');
      await expect(signInButton(page)).toHaveCount(0);
      await page.goto('/orchard');
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      await expect(page.locator('main > .prj-ro > .lp-outer')).toBeVisible();
      await expect(word(page, 'Needs you')).toBeVisible();
      await wordsSettled(page, ['Needs you', 'Live now']);
      await settled(page);
      await expect(page).toHaveScreenshot(`home-archived-${theme}.png`);
    });
  });
}
