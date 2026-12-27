import { expect, test, type Locator, type Page } from '@playwright/test';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { MAYA_STATE, TOM_STATE } from './support/users.ts';

type Counts = { mentions: number; done: number; snoozed: number };
const labels = { mentions: 'Mentions', done: 'Done', snoozed: 'Snoozed' } as const;

function tab(page: Page, label: string): Locator {
  return page.getByRole('navigation', { name: 'Inbox sections' }).getByRole('link', {
    name: new RegExp(`^${label} \\d+$`),
  });
}
async function counts(page: Page): Promise<Counts> {
  const result = { mentions: 0, done: 0, snoozed: 0 };
  for (const key of ['mentions', 'done', 'snoozed'] as const) {
    const link = tab(page, labels[key]);
    await expect(link).toBeVisible();
    const label = (await link.textContent()) ?? '';
    const match = / (\d+)$/.exec(label.trim());
    if (!match?.[1]) throw new Error(`Missing count on ${labels[key]}`);
    result[key] = Number(match[1]);
  }
  return result;
}
async function expectCounts(page: Page, expected: Counts): Promise<void> {
  await expect(async () => {
    expect(await counts(page)).toEqual(expected);
  }).toPass({ timeout: 10_000 });
}
async function postComment(page: Page, text: string): Promise<void> {
  const activation = page.getByRole('button', { name: /^Comment/ });
  const composer = page
    .getByRole('group', { name: 'Comment', exact: true })
    .locator('[contenteditable="true"]');
  await expect(activation.or(composer)).toBeVisible();
  if (await activation.isVisible()) await activation.click();
  await expect(composer).toBeEditable();
  await composer.pressSequentially(text);
  await composer.press('ControlOrMeta+Enter');
  // A persisted row, rather than the composer's optimistic "Sending…" entry. Mention chips show
  // the person's name once the handle resolves (ID2), so `@maya` reads "@Maya Lind".
  const names: Record<string, string> = { '@maya': '@Maya Lind', '@tom': '@Tom Becker' };
  const shown = text.replace(/@(maya|tom)\b/g, (handle) => names[handle] ?? handle);
  await expect(page.locator('article[data-comment-id]').filter({ hasText: shown })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Submit', exact: true })).toBeDisabled();
  await expect(composer).toBeEnabled();
}
/** The Undo button of the toast titled `title` (a replaced toast may still be fading out). */
function undoToast(page: Page, title: string): Locator {
  const toast = page
    .getByRole('region', { name: 'Notifications' })
    .locator('[data-slot="toast"]:not([data-ending-style])')
    .filter({ has: page.getByText(title, { exact: true }) });
  return toast.getByRole('button', { name: 'Undo', exact: true });
}
function inboxGrid(page: Page): Locator {
  return page.getByRole('grid', { name: 'Inbox items' });
}
function focusedRow(page: Page): Locator {
  return inboxGrid(page)
    .getByRole('row')
    .filter({ has: page.locator(':focus') });
}
async function unreadBadge(page: Page): Promise<number> {
  const badge = page.getByRole('banner').getByRole('link', { name: /^Inbox(?:, \d+ unread)?$/ });
  const label = await badge.getAttribute('aria-label');
  return Number(/, (\d+) unread$/.exec(label ?? '')?.[1] ?? 0);
}
async function loadInbox(page: Page): Promise<void> {
  const more = page.getByRole('button', { name: 'Load more', exact: true });
  while (await more.isVisible()) {
    const before = await inboxGrid(page).getAttribute('aria-rowcount');
    await more.click();
    await expect(inboxGrid(page)).not.toHaveAttribute('aria-rowcount', before ?? '');
  }
}

test('@SHL-FR-53 @SHL-FR-54 @SHL-FR-55 @SHL-FR-56 @SHL-FR-32 Inbox triage and a live mention', async ({
  browser,
}) => {
  test.setTimeout(60_000);
  const stamp = Date.now().toString(36);
  const mayaContext = await browser.newContext({ storageState: MAYA_STATE });
  const tomContext = await browser.newContext({ storageState: TOM_STATE });
  try {
    const maya = await mayaContext.newPage();
    const tom = await tomContext.newPage();

    // Counts precede the producer, so async consumers and a reused database cannot change the baseline.
    await maya.goto('/inbox/mentions');
    const before = await counts(maya);
    await tom.goto('/tasks/T-1');
    for (let index = 1; index <= 4; index++) {
      await postComment(tom, `Inbox journey @maya ${stamp} ${String(index)}`);
    }
    const arrived = { ...before, mentions: before.mentions + 4 };
    await expectCounts(maya, arrived);
    const grid = inboxGrid(maya);
    await expect(grid.getByRole('row')).toHaveCount(Math.min(arrived.mentions, 50));

    // Click Undo as soon as it appears, within the toast's five-second lifetime.
    await grid.getByRole('row').first().getByRole('gridcell').nth(1).focus();
    await maya.keyboard.press('e');
    // A replaced toast fades out for a moment, so the Undo is found inside its own toast.
    await undoToast(maya, 'Done').click();
    await expectCounts(maya, arrived);
    await maya.reload();
    await expectCounts(maya, arrived);

    // Triage uses keys, including the snooze menu; Undo uses its toast action.
    await grid.getByRole('row').first().getByRole('gridcell').nth(1).focus();
    await maya.keyboard.press('e');
    await expectCounts(maya, {
      ...arrived,
      mentions: arrived.mentions - 1,
      done: arrived.done + 1,
    });
    await expect(focusedRow(maya)).toHaveCount(1);
    await maya.keyboard.press('h');
    await expect(maya.getByRole('menuitem', { name: /^Tomorrow/ })).toBeVisible();
    await maya.keyboard.press('Home');
    await maya.keyboard.press('ArrowDown');
    await maya.keyboard.press('Enter');
    await expectCounts(maya, {
      mentions: arrived.mentions - 2,
      done: arrived.done + 1,
      snoozed: arrived.snoozed + 1,
    });
    await expect(focusedRow(maya)).toHaveCount(1);
    await maya.keyboard.press('x');
    await maya.keyboard.press('j');
    await maya.keyboard.press('x');
    await expect(grid.getByRole('row', { selected: true })).toHaveCount(2);
    await expect(maya.getByRole('toolbar', { name: 'Selected items' })).toContainText('2 selected');
    await maya.keyboard.press('e');
    await undoToast(maya, 'Marked 2 done').click();
    const restored = {
      mentions: arrived.mentions - 2,
      done: arrived.done + 1,
      snoozed: arrived.snoozed + 1,
    };
    await expectCounts(maya, restored);
    await maya.reload();
    await expectCounts(maya, restored);

    await tom.goto('/inbox/mentions');
    const tomBefore = await counts(tom);
    // An empty tab renders the grid with no rows (no height), so wait for it to exist.
    await expect(inboxGrid(tom)).toBeAttached();
    await loadInbox(tom);
    const mentionTitle = 'You were mentioned in a comment on T-1';
    const mentionRows = inboxGrid(tom).getByRole('row').filter({ hasText: mentionTitle });
    const rowsBefore = await mentionRows.count();
    // Let the existing visible items finish dwell marking before measuring the unread delta.
    await expect(async () => {
      const visibleUnread = await inboxGrid(tom).evaluate((element) => {
        const viewport = element.parentElement?.getBoundingClientRect();
        if (!viewport) throw new Error('Missing Inbox scroll container');
        return [...element.querySelectorAll('[role=row]')].filter((row) => {
          const rect = row.getBoundingClientRect();
          const height = Math.min(rect.bottom, viewport.bottom) - Math.max(rect.top, viewport.top);
          return height >= rect.height / 2 && row.textContent.includes('Unread');
        }).length;
      });
      expect(visibleUnread).toBe(0);
      const response = await tom.request.get('/api/v1/inbox/counts');
      expect(response.ok()).toBe(true);
      const server = (await response.json()) as { unread: number };
      expect(await unreadBadge(tom)).toBe(server.unread);
    }).toPass({ timeout: 10_000 });
    // Dwell marking can lower the badge at any moment, so an exact baseline + 1 is racy. Record
    // every badge value from here on and require one rise, which only the live mention can cause.
    await tom.evaluate(() => {
      const w = window as unknown as { __noReload: boolean; __badgeHistory: number[] };
      w.__noReload = true;
      const read = (): number => {
        const link = document.querySelector(
          '[role=banner] a[aria-label^="Inbox"], header a[aria-label^="Inbox"]',
        );
        return Number(/, (\d+) unread$/.exec(link?.getAttribute('aria-label') ?? '')?.[1] ?? 0);
      };
      w.__badgeHistory = [read()];
      new MutationObserver(() => {
        const value = read();
        if (value !== w.__badgeHistory[w.__badgeHistory.length - 1]) w.__badgeHistory.push(value);
      }).observe(document.body, {
        subtree: true,
        childList: true,
        attributes: true,
        attributeFilter: ['aria-label'],
      });
    });

    await maya.goto('/tasks/T-1');
    await Promise.all([
      expect
        .poll(
          () =>
            tom.evaluate(() => {
              const history = (window as unknown as { __badgeHistory: number[] }).__badgeHistory;
              return history.some((value, index) => index > 0 && value > (history[index - 1] ?? 0));
            }),
          { timeout: 10_000, intervals: [50, 100] },
        )
        .toBe(true),
      postComment(maya, `Hello @tom ${stamp}`),
    ]);
    await expect(tab(tom, 'Mentions')).toHaveAccessibleName(
      `Mentions ${String(tomBefore.mentions + 1)}`,
    );
    await loadInbox(tom);
    await expect(mentionRows).toHaveCount(rowsBefore + 1, { timeout: 10_000 });
    expect(
      await tom.evaluate(() => (window as unknown as { __noReload?: boolean }).__noReload),
    ).toBe(true);

    await expectNoSeriousA11yViolations(tom);
    await expectNoSeriousA11yViolations(maya);
  } finally {
    await mayaContext.close();
    await tomContext.close();
  }
});
