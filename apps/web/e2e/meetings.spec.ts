import { expect, test, type Page } from '@playwright/test';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { MAYA_STATE, TOM_STATE } from './support/users.ts';

/*
 * The Meetings journey on the seeded backend (CC2 plan G11): Maya opens a meeting from the Calls
 * list, finds a word in its transcript, accepts a suggested action item through Tasks' peek and
 * skips another meeting. The meetings are the development seed's (`meetings/impl/src/seed.rs`):
 * Growth sync (three suggested tasks), the Northwind check-in, Maya and Tom's private 1:1 and the
 * vendor prep the seed already skipped. No other spec reads these, so the writes here are safe in
 * a shared run. Dates are relative to the run, so nothing below asserts a day label.
 */

test.use({ storageState: MAYA_STATE });

const GROWTH = 'Growth sync';
const NORTHWIND = 'Northwind: pilot week 3 check-in';
const VENDOR = 'Vendor negotiation prep';
const ONE_ON_ONE = 'Maya and Tom: 1:1';

const calls = (page: Page) => page.getByRole('region', { name: 'Calls' });
const callLink = (page: Page, title: string) =>
  calls(page).getByRole('link', { name: new RegExp(title.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')) });
const scan = (page: Page) => expectNoSeriousA11yViolations(page);
const meeting = (page: Page) => page.getByRole('article', { name: 'Meeting' });

async function openMeetings(page: Page): Promise<void> {
  await page.goto('/');
  await page
    .getByRole('navigation', { name: 'Modules' })
    .getByRole('link', { name: 'Meetings', exact: true })
    .click();
  await expect(page).toHaveURL((url) => url.pathname.startsWith('/default/meetings'));
  await expect(callLink(page, GROWTH)).toBeVisible();
}

test('@MTG-FR-50 @MTG-FR-30 Maya opens a seeded meeting: summary, chapters and the details rail', async ({
  page,
}) => {
  await openMeetings(page);

  // The list is grouped by day and shows every seeded call, the skipped one with its pill.
  await expect(
    calls(page)
      .getByRole('group', { name: /^(Today|This week|Earlier)$/ })
      .filter({ has: page.getByRole('link', { name: new RegExp(GROWTH) }) }),
  ).toHaveCount(1);
  await expect(callLink(page, NORTHWIND)).toBeVisible();
  await expect(callLink(page, ONE_ON_ONE)).toBeVisible();
  await expect(callLink(page, VENDOR)).toContainText('Not imported');
  await expect(callLink(page, GROWTH)).not.toContainText('Not imported');

  await callLink(page, GROWTH).click();
  await expect(page).toHaveURL(/\/default\/meetings\/M-\d+/);
  const detail = meeting(page);
  await expect(detail.getByRole('heading', { name: GROWTH, level: 2 })).toBeVisible();
  await expect(detail.getByText('From Granola', { exact: true })).toBeVisible();
  await expect(detail.getByText(/annual-billing default/)).toBeVisible();
  await expect(detail.getByRole('heading', { name: 'Chapters' })).toBeVisible();
  for (const chapter of ['Pricing test', 'Webinar', 'Next test: trial length', 'Recap']) {
    await expect(detail.getByRole('link', { name: new RegExp(chapter) })).toBeVisible();
  }

  const rail = page.getByRole('complementary', { name: 'Meeting details' });
  await expect(rail.getByText('Meeting type')).toBeVisible();
  for (const name of ['Maya Lind', 'Sofia Reyes', 'Priya Nair', 'Tom Becker']) {
    await expect(rail.getByText(name, { exact: true }).first()).toBeVisible();
  }
  await expect(rail.getByText('Extend the pricing test to 21 days; no early call')).toBeVisible();
  await scan(page);
});

test('@MTG-FR-23 @MTG-FR-53 finding a word in the transcript counts and highlights its lines; a chapter marks the current line', async ({
  page,
}) => {
  await openMeetings(page);
  await callLink(page, GROWTH).click();
  await meeting(page)
    .getByRole('tab', { name: /^Transcript/ })
    .click();
  await expect(page).toHaveURL((url) => url.searchParams.get('tab') === 'transcript');
  const lines = meeting(page).getByRole('list', { name: 'Transcript' }).getByRole('listitem');
  await expect(lines).toHaveCount(11);
  await expect(meeting(page).getByText('From Granola · 11 lines')).toBeVisible();

  // "webinar" is said in four lines of the seeded transcript (case-insensitive).
  await meeting(page).getByRole('searchbox', { name: 'Find in transcript' }).fill('webinar');
  await expect(meeting(page).getByText(/^\d+ matche?s?$/)).toBeVisible();
  const matched = lines.and(page.locator('[data-match]'));
  await expect(matched.first()).toBeVisible();
  const count = await matched.count();
  expect(count).toBeGreaterThanOrEqual(2);
  await expect(meeting(page).getByText(String(count) + ' matches', { exact: true })).toBeVisible();
  await expect(matched.first().locator('mark')).not.toHaveCount(0);

  // A chapter link opens the transcript at its moment and marks that line as the current one.
  await meeting(page).getByRole('searchbox', { name: 'Find in transcript' }).fill('');
  await meeting(page)
    .getByRole('tab', { name: /^Summary/ })
    .click();
  await meeting(page)
    .getByRole('link', { name: /Next test: trial length/ })
    .click();
  await expect(page).toHaveURL(
    (url) => url.searchParams.get('tab') === 'transcript' && url.searchParams.has('t'),
  );
  const current = lines.and(page.locator('[data-now]'));
  await expect(current).toHaveCount(1);
  await expect(current).toContainText('Next experiment');
  await scan(page);
});

test('@MTG-FR-43 @MTG-FR-44 an action item becomes a task in Tasks peek and the meeting follows', async ({
  page,
}) => {
  test.setTimeout(60_000);
  await openMeetings(page);
  await callLink(page, GROWTH).click();
  await meeting(page)
    .getByRole('tab', { name: /^Action items/ })
    .click();
  await expect(meeting(page).getByText('0 of 3 are tasks')).toBeVisible();

  const text = 'Write the trial-length test proposal with hypothesis and guardrails';
  const row = meeting(page)
    .getByRole('list', { name: 'Action items' })
    .getByRole('listitem')
    .filter({ hasText: text });
  await row.getByRole('button', { name: 'Create task' }).click();

  // Tasks' own peek opens the suggested task; Maya accepts it there.
  const peek = page.getByRole('dialog');
  await expect(peek.getByRole('heading', { name: text })).toBeVisible();
  await peek.getByRole('button', { name: 'Accept', exact: true }).click();
  await expect(peek.getByRole('button', { name: 'Accept', exact: true })).toHaveCount(0);
  await page.keyboard.press('Escape');
  await expect(page.getByRole('dialog')).toHaveCount(0);

  // The consumer (`meetings.task_state`, run by the worker) mirrors the acceptance into the
  // meeting and emits `meetings.meeting.updated`; the live frame refreshes the page.
  await expect(meeting(page).getByText('1 of 3 are tasks')).toBeVisible({ timeout: 30_000 });
  await expect(row.getByRole('button', { name: 'Create task' })).toHaveCount(0);
  await expect(row.getByRole('link').first()).toBeVisible();
  await expect(
    page
      .getByRole('complementary', { name: 'Meeting details' })
      .getByRole('link', { name: new RegExp(text.slice(0, 20)) }),
  ).toBeVisible();
  await scan(page);
});

test('@MTG-FR-14 @MTG-FR-71 a meeting is skipped from the More menu after a confirmation', async ({
  page,
}) => {
  await openMeetings(page);
  await callLink(page, NORTHWIND).click();
  await expect(meeting(page).getByRole('heading', { name: NORTHWIND, level: 2 })).toBeVisible();

  await meeting(page).getByRole('button', { name: 'More actions' }).click();
  await page.getByRole('menuitem', { name: "Don't import" }).click();
  const dialog = page.getByRole('dialog', { name: "Don't import this meeting?" });
  await scan(page);
  await dialog.getByRole('button', { name: "Don't import" }).click();

  const notImported = meeting(page).getByRole('region', { name: 'Not imported' });
  await expect(notImported).toBeVisible();
  await expect(notImported.locator('span')).not.toHaveCount(0);
  await expect(meeting(page).getByRole('tab')).toHaveCount(0);
  await expect(callLink(page, NORTHWIND)).toContainText('Not imported');
  await scan(page);
});

test.describe('a member', () => {
  test.use({ storageState: TOM_STATE });

  test('@MTG-FR-72 Tom sees the calls he took part in', async ({ page }) => {
    await openMeetings(page);
    await expect(callLink(page, ONE_ON_ONE)).toBeVisible();
    await callLink(page, ONE_ON_ONE).click();
    await expect(meeting(page).getByRole('heading', { name: ONE_ON_ONE, level: 2 })).toBeVisible();
    await expect(page.getByRole('img', { name: 'Private meeting' }).first()).toBeVisible();
    await scan(page);
  });
});
