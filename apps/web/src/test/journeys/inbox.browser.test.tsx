import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterAll, afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { page, userEvent as browserUser } from 'vitest/browser';
import { worker } from '@/mocks/browser';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockComments, resetMockComments } from '@/mocks/comments';
import { mockInbox, raiseMockItem, resetMockInbox, type MockInboxItem } from '@/mocks/inbox';
import { subIdsFor } from '@/mocks/realtime';
import { resetMockTasks } from '@/mocks/tasks';
import { resetMockViews } from '@/mocks/views';
import type { BatchBody } from '@/shell/inbox/api';
import { MAYA, connected, resetWorld, startApp, stopAllApps } from './widget-app';

beforeEach(async () => {
  await resetWorld();
  resetMockTasks();
  resetMockInbox();
  resetMockComments();
  resetMockViews();
});
afterEach(() => {
  stopAllApps();
  worker.resetHandlers();
});
afterAll(() => {
  vi.unstubAllEnvs();
});

function required<T>(value: T | undefined | null): T {
  if (value == null) throw new Error('Missing journey fixture');
  return value;
}
function seed(count: number, seen = false): MockInboxItem[] {
  required(mockInbox.items.get(MAYA)).clear();
  const createdAt = Date.now() - 60_000;
  return Array.from({ length: count }, (_, index) =>
    raiseMockItem(MAYA, {
      title: `Journey mention ${String(index + 1)}`,
      created_at: new Date(createdAt - index * 1000).toISOString(),
      seen_at: seen ? '2026-10-24T12:00:00Z' : null,
    }),
  );
}
const grid = () => screen.getByRole('grid', { name: 'Inbox items' });
const rows = () => within(grid()).getAllByRole('row');
const mainCell = (row: HTMLElement) => required(within(row).getAllByRole('gridcell')[1]);
const focusedRow = () => required(document.activeElement?.closest<HTMLElement>('[role=row]'));
const batches = () => mockInbox.requests.filter((r) => r.path.endsWith('items:batchUpdate'));
const batchBody = (index: number) => required(batches()[index]).body as BatchBody;
async function expectCounts(mentions: number, done: number, snoozed: number) {
  await waitFor(() => {
    const tabs = within(screen.getByRole('navigation', { name: 'Inbox sections' }));
    for (const [label, count] of [
      ['Mentions', mentions],
      ['Done', done],
      ['Snoozed', snoozed],
    ] as const)
      expect(tabs.getByRole('link', { name: `${label} ${String(count)}` })).toBeVisible();
  });
}
async function undo(user: ReturnType<typeof userEvent.setup>, title: string | RegExp) {
  const toasts = await screen.findByRole('region', { name: 'Notifications' });
  await within(toasts).findByText(title, { exact: true });
  await user.click(await within(toasts).findByRole('button', { name: 'Undo' }));
}

describe('shell screens over the MSW worker and socket in Chromium', () => {
  it('@SHL-FR-54 Undo restores single done, bulk done, snooze and done from Snoozed with tab counts', async () => {
    const items = seed(4, true);
    const first = required(items[0]);
    const user = userEvent.setup();
    await startApp('/inbox/mentions');
    await screen.findByRole('grid', { name: 'Inbox items' });
    await expectCounts(4, 0, 0);

    mainCell(required(rows()[0])).focus();
    await user.keyboard('e');
    await undo(user, 'Done');
    await screen.findByText(first.title);
    await expectCounts(4, 0, 0);
    expect(batches().map((request) => (request.body as BatchBody).action)).toEqual([
      'done',
      'reopen',
    ]);

    mainCell(required(rows()[0])).focus();
    await user.keyboard('xjx');
    const selected = within(grid()).getAllByRole('row', { selected: true });
    expect(selected).toHaveLength(2);
    const selectedTitles = selected.map(
      (row) => required(items.find((item) => item.id === row.dataset.itemId)).title,
    );
    await user.keyboard('e');
    await undo(user, 'Marked 2 done');
    for (const title of selectedTitles) await screen.findByText(title);
    await expectCounts(4, 0, 0);
    expect(batchBody(3).items).toHaveLength(2);

    mainCell(required(rows()[0])).focus();
    await user.keyboard('h');
    await user.click(await screen.findByRole('menuitem', { name: /Tomorrow/ }));
    await undo(user, /^Snoozed until /);
    await screen.findByText(first.title);
    await expectCounts(4, 0, 0);
    expect(batchBody(5).action).toBe('unsnooze');

    mainCell(required(rows()[0])).focus();
    await user.keyboard('h');
    await user.click(await screen.findByRole('menuitem', { name: /Tomorrow/ }));
    await expectCounts(3, 0, 1);
    const until = required(mockInbox.items.get(MAYA)?.get(first.id)?.snoozed_until);
    await user.click(
      within(screen.getByRole('navigation', { name: 'Inbox sections' })).getByRole('link', {
        name: 'Snoozed 1',
      }),
    );
    await screen.findByText(first.title);
    mainCell(required(rows()[0])).focus();
    await user.keyboard('e');
    await undo(user, 'Done');
    await screen.findByText(first.title);
    await expectCounts(3, 0, 1);
    expect(mockInbox.items.get(MAYA)?.get(first.id)).toMatchObject({
      state: 'snoozed',
      snoozed_until: until,
    });
  });

  it('@SHL-FR-56 a live Inbox item preserves focus and updates the badge and document title without reloading', async () => {
    seed(3, true);
    const app = await startApp('/inbox/mentions');
    await screen.findByRole('grid', { name: 'Inbox items' });
    await connected();
    await waitFor(() => {
      expect(subIdsFor('user:me').length).toBeGreaterThan(0);
      expect(document.title).toBe('Inbox · Wrapt');
    });
    const cell = mainCell(required(rows()[1]));
    cell.focus();
    const marker = document.createElement('span');
    app.container.append(marker);

    const item = raiseMockItem(MAYA, { title: 'A live mention from Tom' });
    await screen.findByText(item.title);
    expect(cell).toHaveFocus();
    expect(app.container).toContainElement(marker);
    expect(app.location.navigations).toEqual([]);
    expect(await screen.findByRole('link', { name: 'Inbox, 1 unread' })).toBeVisible();
    await waitFor(() => {
      expect(document.title).toBe('(1) Inbox · Wrapt');
    });
    expect(cell).toHaveFocus();
  }, 30_000);

  it('@SHL-FR-53 @SHL-FR-54 @SHL-FR-55 triages single and selected rows entirely by keyboard and sends batches immediately', async () => {
    const items = seed(6, true);
    const user = userEvent.setup();
    await startApp('/inbox/mentions');
    await screen.findByRole('grid', { name: 'Inbox items' });
    mainCell(required(rows()[0])).focus();
    await user.keyboard('j');
    expect(focusedRow()).toHaveTextContent('Journey mention 2');

    // Keep the response pending: removal and transmission must precede the acknowledgement.
    mockInbox.delayMs = 250;
    await user.keyboard('e');
    expect(screen.queryByText('Journey mention 2')).toBeNull();
    await waitFor(
      () => {
        expect(batches()[0]).toMatchObject({ body: { action: 'done' } });
        expect(batches()[0]?.endedAt).toBeUndefined();
      },
      { timeout: 1000 },
    );
    mockInbox.delayMs = 0;
    await waitFor(() => {
      expect(batches()[0]?.endedAt).toBeTypeOf('number');
      expect(focusedRow()).toHaveTextContent('Journey mention 3');
    });

    await user.keyboard('h');
    await screen.findByRole('menuitem', { name: /Tomorrow/ });
    await user.keyboard('{Home}{ArrowDown}{Enter}');
    await waitFor(() => {
      expect(screen.queryByText('Journey mention 3')).toBeNull();
      expect(grid()).toContainElement(focusedRow());
    });
    await user.keyboard('xjx');
    const selected = within(grid()).getAllByRole('row', { selected: true });
    expect(selected).toHaveLength(2);
    const selectedIds = selected.map((row) => required(row.dataset.itemId));
    mockInbox.delayMs = 250;
    await user.keyboard('e');
    for (const id of selectedIds) {
      expect(screen.queryByText(required(items.find((item) => item.id === id)).title)).toBeNull();
    }
    await waitFor(
      () => {
        expect(batchBody(2)).toMatchObject({ action: 'done', ids: selectedIds });
        expect(batches()[2]?.endedAt).toBeUndefined();
      },
      { timeout: 1000 },
    );
    mockInbox.delayMs = 0;
    expect(batchBody(0)).toMatchObject({ action: 'done', ids: [required(items[1]).id] });
    expect(batchBody(1)).toMatchObject({ action: 'snooze', ids: [required(items[2]).id] });
    expect(Date.parse(required(batchBody(1).until))).toBeGreaterThan(Date.now());
    const keys = batches().map((request) => request.idempotencyKey);
    expect(keys.every((key) => typeof key === 'string' && key.length > 0)).toBe(true);
    expect(new Set(keys).size).toBe(3);
    await waitFor(() => {
      expect(batches().every((request) => request.endedAt !== undefined)).toBe(true);
    });
    await screen.findByText('Marked 2 done');
  });

  it('@SHL-FR-50 virtualises 500 items, keeps J focus rendered, marks scrolled rows seen after dwell and lets U cancel queued seen', async () => {
    const items = seed(500);
    const user = userEvent.setup();
    const app = await startApp('/inbox/mentions');
    await screen.findByRole('grid', { name: 'Inbox items' });
    // Exercise actual keyset pages, rather than placing data directly in the query cache.
    for (let loaded = 50; loaded < 500; loaded += 50) {
      await page.getByRole('button', { name: 'Load more' }).click();
      await waitFor(() => {
        expect(grid()).toHaveAttribute('aria-rowcount', String(loaded + 50));
      });
    }
    expect(rows().length).toBeLessThan(80);
    const initialWindowEnd = Math.max(...rows().map((row) => Number(row.dataset.index)));
    mainCell(required(rows()[0])).focus();
    const targetIndex = initialWindowEnd + 20;
    for (let index = 0; index < targetIndex; index++) await user.keyboard('j');
    expect(focusedRow()).toHaveAttribute('aria-rowindex', String(targetIndex + 1));
    expect(focusedRow()).toBeVisible();
    expect(rows().length).toBeLessThan(80);
    expect(required(grid().parentElement).scrollTop).toBeGreaterThan(0);

    // Measure dwell from an explicit scroll into a fresh window, independently of how slowly
    // the keyboard events ran. The active row remains mounted outside that window.
    const target = required(items[400]);
    expect(required(mockInbox.items.get(MAYA)).get(target.id)?.seen_at).toBeNull();
    const arrivedAt = Date.now();
    required(grid().parentElement).scrollTo({ top: 400 * 40 });
    await waitFor(() => {
      expect(required(mockInbox.items.get(MAYA)).get(target.id)?.seen_at).not.toBeNull();
    });
    const dwellBatch = required(
      batches().find(
        (request) =>
          (request.body as { action: string; ids: string[] }).action === 'seen' &&
          (request.body as { ids: string[] }).ids.includes(target.id),
      ),
    );
    expect(dwellBatch.startedAt - arrivedAt).toBeGreaterThanOrEqual(900);
    await waitFor(() => {
      expect(app.queryClient.isFetching()).toBe(0);
    });

    // Move to a fresh window and hold the automatic seen of the rows that come into view; mark
    // the focused one unread while its seen is in flight. The unread must be sent after that seen
    // and the row must end unread (the queued-seen variant is proven in writes.test.ts).
    const before = batches().length;
    mockInbox.delayMs = 1500;
    for (let index = 0; index < 41; index++) await user.keyboard('j');
    const unreadId = required(focusedRow().dataset.itemId);
    const touching = () =>
      batches()
        .slice(before)
        .filter((request) => ((request.body as BatchBody).ids ?? []).includes(unreadId));
    await waitFor(
      () => {
        const seen = touching().find((request) => (request.body as BatchBody).action === 'seen');
        expect(seen).toBeDefined();
        expect(seen?.endedAt).toBeUndefined();
      },
      { timeout: 5000 },
    );
    await user.keyboard('u');
    mockInbox.delayMs = 0;
    await waitFor(
      () => {
        const seen = required(
          touching().find((request) => (request.body as BatchBody).action === 'seen'),
        );
        const last = required(touching().at(-1));
        expect(last.body).toMatchObject({ action: 'unread', ids: [unreadId] });
        expect(last.endedAt).toBeTypeOf('number');
        expect(last.startedAt).toBeGreaterThanOrEqual(required(seen.endedAt));
        expect(required(mockInbox.items.get(MAYA)).get(unreadId)?.seen_at).toBeNull();
        expect(within(focusedRow()).getByText('Unread')).toBeInTheDocument();
      },
      { timeout: 5000 },
    );
    // The unread response follows the queued seen attempt; wait for their refetches too.
    await waitFor(() => {
      expect(app.queryClient.isFetching()).toBe(0);
      expect(batches().every((request) => request.endedAt !== undefined)).toBe(true);
    });
    expect(mainCell(focusedRow())).toHaveFocus();
    expect(
      batches()
        .slice(before)
        .filter(
          (r) =>
            (r.body as { action: string; ids: string[] }).action === 'seen' &&
            (r.body as { ids: string[] }).ids.includes(unreadId),
        ),
    ).toHaveLength(1);
    expect(required(mockInbox.items.get(MAYA)).get(unreadId)?.seen_at).toBeNull();
    // A budget, not a speed requirement (owner rule: no performance gates in tests). The journey
    // takes about 13 s alone and 26–32 s on CI, but over 45 s when the browser project shares the
    // runner with both story projects for its whole length, as the Threads journey's 120 s allows.
  }, 120_000);

  it('@SHL-FR-32 @SHL-FR-26 posts a comment with mention and ref chips and delivers Tom’s Inbox item', async () => {
    worker.use(
      http.get('/api/v1/search', () =>
        HttpResponse.json({
          groups: [
            {
              kind: 'task',
              total_estimate: 1,
              next_cursor: null,
              items: [
                {
                  ref: 'T-2',
                  kind: 'task',
                  title: 'Another task',
                  highlights: { title: [], snippet: [] },
                  chip: { status: null },
                },
              ],
            },
          ],
          next_cursor: null,
          truncated: false,
        }),
      ),
    );
    await startApp('/tasks/T-1');
    await browserUser.click(await screen.findByRole('button', { name: /^Comment/ }));
    const composer = () =>
      required(
        screen
          .getByRole('group', { name: 'Comment' })
          .querySelector<HTMLElement>('[contenteditable="true"]'),
      );
    await waitFor(() => expect(composer()).toHaveFocus());
    await browserUser.keyboard('Journey hello @to');
    const people = await screen.findByRole('listbox', { name: 'People' });
    const tomOption = await within(people).findByRole('option', { name: /Tom Becker @tom/ });
    expect(tomOption).toHaveAttribute('aria-selected', 'true');
    await browserUser.keyboard('{Enter}');
    expect(composer().querySelector('[data-type="mention"][data-handle="tom"]')).not.toBeNull();
    await browserUser.keyboard('and [[[[T-2');
    const refs = await screen.findByRole('listbox', { name: 'Matching items' });
    await within(refs).findByRole('option', { name: /T-2/ });
    await browserUser.keyboard('{Enter}');
    expect(composer().querySelector('[data-type="entity-ref"]')).not.toBeNull();
    await browserUser.click(screen.getByRole('button', { name: 'Submit' }));
    await waitFor(() => {
      expect(mockComments.requests.find((r) => r.method === 'POST')?.body).toMatchObject({
        body_md: 'Journey hello @tom and [[T-2]]\n',
      });
    });
    const posted = required(
      [...required(mockComments.items.get('T-1')).values()].find(
        (comment) => comment.body_md === 'Journey hello @tom and [[T-2]]\n',
      ),
    );
    // The comment can re-render after posting (the server's copy replaces the optimistic one), so
    // each attempt queries the article afresh instead of holding a node that may be detached.
    const article = () =>
      required(document.querySelector<HTMLElement>(`[data-comment-id="${posted.id}"]`));
    // The chip shows the person's name once the people lookup resolves.
    await waitFor(
      () => {
        expect(within(article()).getByText('@Tom Becker', { selector: 'span' })).toBeVisible();
      },
      { timeout: 5000 },
    );
    await waitFor(() => {
      expect(within(article()).getByRole('link', { name: /T-2/ })).toHaveAttribute(
        'href',
        '/r/T-2',
      );
    });
    const tom = required(MOCK_USERS[1]).user.id;
    expect([...required(mockInbox.items.get(tom)).values()]).toEqual([
      expect.objectContaining({
        type_id: 'comments.mention',
        class: 'mention',
        subject_ref: 'T-1',
        actor_user_id: MAYA,
      }),
    ]);
    await waitFor(() => {
      expect(composer()).toBeEnabled();
    });
  });
});
