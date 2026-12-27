import { required } from '@/test/inbox-app';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse, delay } from 'msw';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { auxKey, listKey } from '@wrapt/api-client/query';
import { attachToQueryClient, RealtimeClient } from '@wrapt/api-client/realtime';
import { createMockRealtimeServer } from '@wrapt/api-client/realtime/testing';
import { registryFromLayer } from '@/data/realtime';
import { mockInbox, raiseMockItem } from '@/mocks/inbox';
import { inboxServer, inboxUser, openInbox, seedInbox, setupInboxTests } from '@/test/inbox-app';
import { runAxe } from '@/test/axe';
import { deferred } from '@/test/data-layer';
import { invalidateInbox } from './api';
setupInboxTests();
afterEach(() => {
  inboxServer.events.removeAllListeners();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});
const grid = () => screen.getByRole('grid', { name: 'Inbox items' });
const row = (title: string) => within(grid()).getByText(title).closest('[role=row]') as HTMLElement;
const posts = () => mockInbox.requests.filter((r) => r.method === 'POST');
function writeEvents() {
  const events: string[] = [];
  inboxServer.events.on('request:start', ({ request }) => {
    if (request.method === 'POST') events.push('request');
  });
  inboxServer.events.on('response:mocked', ({ request }) => {
    if (request.method === 'POST') events.push('response');
  });
  return events;
}
async function menu(title: string) {
  await userEvent.click(within(row(title)).getByRole('button', { name: /Actions for/ }));
}
describe('Inbox @SHL-FR-50 @SHL-FR-51 @SHL-FR-52 @SHL-FR-53 @SHL-FR-54 @SHL-FR-55', () => {
  it('reveals row menus on hover or focus and keeps the primary action bordered and visible (D41)', async () => {
    seedInbox(2);
    await openInbox();
    await screen.findByRole('grid');
    const item = row('Notification 1');
    expect(item).toHaveClass('group/inbox-row');
    const actions = within(item).getByRole('button', { name: 'Actions for Notification 1' });
    expect(actions).toHaveClass(
      'opacity-0',
      'group-hover/inbox-row:opacity-100',
      'group-focus-within/inbox-row:opacity-100',
      'data-popup-open:opacity-100',
    );
    expect(actions).not.toHaveAttribute('aria-hidden');
    expect(actions).toHaveAttribute('tabindex', '-1');
    const primary = within(item).getByRole('button', { name: 'Reply Notification 1' });
    expect(primary).toHaveClass('border-line-2', 'bg-surface');
    expect(primary).not.toHaveClass('opacity-0');
  });

  it('shows all row checkboxes at rest while any row is selected and hides them again on clear (D41)', async () => {
    seedInbox(2);
    await openInbox();
    await screen.findByRole('grid');
    const boxes = () => within(grid()).getAllByRole('checkbox');
    for (const checkbox of boxes()) {
      expect(checkbox).toHaveClass(
        'opacity-0',
        'group-hover/inbox-row:opacity-100',
        'group-focus-within/inbox-row:opacity-100',
      );
      expect(checkbox).not.toHaveAttribute('aria-hidden');
    }
    expect(screen.getByRole('checkbox', { name: 'Select all in view' })).not.toHaveClass(
      'opacity-0',
    );
    await userEvent.click(required(boxes()[0]));
    for (const checkbox of boxes()) {
      expect(checkbox).not.toHaveClass('opacity-0');
      expect(checkbox).toHaveClass('opacity-100');
    }
    await userEvent.click(required(boxes()[0]));
    for (const checkbox of boxes()) expect(checkbox).toHaveClass('opacity-0');
  });

  it.each(['right-click', 'Shift+F10', 'ContextMenu'])(
    'opens the row menu with %s from a focused cell and returns focus on Escape (D41)',
    async (gesture) => {
      seedInbox(2);
      const { router } = await openInbox();
      await screen.findByRole('grid');
      const item = row('Notification 1');
      const cell = required(within(item).getAllByRole('gridcell')[1]);
      cell.focus();
      if (gesture === 'right-click') fireEvent.contextMenu(cell);
      else
        fireEvent.keyDown(
          cell,
          gesture === 'Shift+F10' ? { key: 'F10', shiftKey: true } : { key: 'ContextMenu' },
        );
      expect(await screen.findByRole('menuitem', { name: 'Mark read' })).toBeVisible();
      expect(screen.getByRole('menuitem', { name: 'Select' })).toBeVisible();
      expect(router.state.location.search).toEqual({});
      await userEvent.keyboard('{Escape}');
      await waitFor(() => {
        expect(screen.queryByRole('menu')).toBeNull();
      });
      expect(grid()).toContainElement(document.activeElement as HTMLElement);
      expect(within(item).getAllByRole('gridcell')).toHaveLength(4);
    },
  );

  it('@SHL-FR-55 sends an accepted unread after an in-flight seen even when the tab remounts', async () => {
    const events = writeEvents();
    const item = required(seedInbox(1)[0]);
    const { router } = await openInbox();
    await screen.findByRole('grid');
    const gate = deferred<undefined>();
    mockInbox.holdWrites = gate.promise;
    try {
      required(within(row(item.title)).getAllByRole('gridcell')[1]).focus();
      await userEvent.keyboard('u');
      await waitFor(() => {
        expect(posts()[0]?.body).toMatchObject({ action: 'seen' });
      });
      expect(posts()[0]?.endedAt).toBeUndefined();
      await waitFor(() => {
        expect(within(row(item.title)).queryByText('Unread')).toBeNull();
      });
      await userEvent.keyboard('u');
      const previousGrid = grid();
      await act(() => router.navigate({ to: '/inbox/$tab', params: { tab: 'mentions' } }));
      await screen.findByRole('grid');
      expect(previousGrid).not.toBeInTheDocument();
      gate.resolve(undefined);
      await waitFor(() => {
        expect(posts().map((post) => post.body)).toMatchObject([
          { action: 'seen' },
          { action: 'unread' },
        ]);
      });
      await waitFor(() => {
        expect(posts()[1]?.endedAt).toBeDefined();
      });
      expect(mockInbox.items.get(inboxUser.id)?.get(item.id)?.seen_at).toBeNull();
      await waitFor(() => {
        expect(events).toEqual(['request', 'response', 'request', 'response']);
      });
    } finally {
      gate.resolve(undefined);
    }
  }, 15_000);

  it('@SHL-FR-55 serializes a second tab view’s write behind the first tab view’s item lock', async () => {
    const events = writeEvents();
    const item = required(seedInbox(1)[0]);
    const { router } = await openInbox();
    await screen.findByRole('grid');
    const gate = deferred<undefined>();
    mockInbox.holdWrites = gate.promise;
    try {
      required(within(row(item.title)).getAllByRole('gridcell')[1]).focus();
      await userEvent.keyboard('u');
      await waitFor(() => {
        expect(posts()[0]?.body).toMatchObject({ action: 'seen' });
      });
      expect(posts()[0]?.endedAt).toBeUndefined();
      await act(() => router.navigate({ to: '/inbox/$tab', params: { tab: 'mentions' } }));
      await screen.findByRole('grid');
      await userEvent.click(within(row(item.title)).getByRole('checkbox'));
      await userEvent.click(
        within(screen.getByRole('toolbar', { name: 'Selected items' })).getByRole('button', {
          name: 'Mark unread',
        }),
      );
      gate.resolve(undefined);
      await waitFor(() => {
        expect(posts()[1]?.endedAt).toBeDefined();
      });
      expect(posts().map((post) => post.body)).toMatchObject([
        { action: 'seen' },
        { action: 'unread' },
      ]);
      await waitFor(() => {
        expect(events).toHaveLength(4);
      });
      expect(events).toEqual(['request', 'response', 'request', 'response']);
      expect(mockInbox.items.get(inboxUser.id)?.get(item.id)?.seen_at).toBeNull();
    } finally {
      gate.resolve(undefined);
    }
  }, 15_000);

  it('keeps a Load more request when an Inbox invalidation interrupts the next page @SHL-FR-50', async () => {
    seedInbox(300);
    const app = await openInbox();
    await screen.findByRole('grid');
    await waitFor(() => {
      expect(app.queryClient.isFetching()).toBe(0);
    });
    mockInbox.delayMs = 150;
    await userEvent.click(screen.getByRole('button', { name: 'Load more' }));
    await waitFor(() => {
      expect(app.queryClient.isFetching()).toBe(1);
    });
    mockInbox.delayMs = 0;
    await invalidateInbox(app.layer);
    await waitFor(() => {
      expect(grid()).toHaveAttribute('aria-rowcount', '100');
    });
  }, 10_000);
  it('drops a selection excluded by filters before acting on the focused row', async () => {
    const items = seedInbox(2);
    const other = required(items[1]);
    other.class = 'alert';
    other.type_id = 'metering.budget_threshold';
    await openInbox();
    await screen.findByRole('grid');
    await userEvent.click(within(row(other.title)).getByRole('checkbox'));
    await userEvent.click(screen.getByRole('button', { name: 'Class' }));
    await userEvent.click(await screen.findByRole('menuitemcheckbox', { name: 'Mentions' }));
    await userEvent.keyboard('{Escape}');
    expect(screen.queryByRole('toolbar', { name: 'Selected items' })).toBeNull();
    required(within(row('Notification 1')).getAllByRole('gridcell')[1]).focus();
    await userEvent.keyboard('e');
    await waitFor(() => {
      expect(posts()[0]?.body).toMatchObject({ action: 'done', ids: [required(items[0]).id] });
    });
    expect(mockInbox.items.get(inboxUser.id)?.get(other.id)?.state).toBe('open');
  });
  it('renders grouped, folded and overflow rows with real actor names @SHL-FR-31', async () => {
    await openInbox();
    await screen.findByRole('grid');
    expect(within(grid()).getByText('3 items')).toBeInTheDocument();
    expect(within(grid()).getByText('+4 more')).toBeInTheDocument();
    expect(within(grid()).getByText('4 more mentions')).toBeInTheDocument();
    expect(screen.getAllByRole('heading', { level: 1 })).toHaveLength(1);
    expect((await within(grid()).findAllByText(/Tom Becker/)).length).toBeGreaterThan(0);
  });
  it('opens the detail with Markdown refs and state without fetching chip titles', async () => {
    const [item] = seedInbox(1);
    const { router } = await openInbox(`/inbox?item=${required(item).id}`);
    expect(
      await screen.findByRole('heading', { level: 2, name: 'Notification 1' }),
    ).toBeInTheDocument();
    // The Markdown renderer is a lazy chunk: the body appears once it has loaded.
    await waitFor(() => {
      expect(screen.getByRole('region', { name: 'Item detail' })).toHaveTextContent(
        'Please take a look at',
      );
    });
    expect(
      screen.getByRole('region', { name: 'Item detail' }).querySelector('a[data-ref="T-1"]'),
    ).toHaveAttribute('href', '/r/T-1');
    expect(router.state.location.search).toMatchObject({ item: required(item).id });
  });
  it('sends Done at once, hides the row while pending and offers Undo after success', async () => {
    seedInbox(1);
    mockInbox.delayMs = 150;
    await openInbox();
    await screen.findByRole('grid');
    await menu('Notification 1');
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Done' }));
    expect(within(grid()).queryByText('Notification 1')).toBeNull();
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toMatchObject({ action: 'done' });
    expect(
      await within(screen.getByRole('region', { name: 'Notifications' })).findByText('Done'),
    ).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Undo' })).toBeInTheDocument();
  });
  it('restores failed bulk writes and Retry reuses the Idempotency-Key', async () => {
    seedInbox(3);
    await openInbox();
    await screen.findByRole('grid');
    for (const title of ['Notification 1', 'Notification 2', 'Notification 3'])
      await userEvent.click(within(row(title)).getByRole('checkbox'));
    mockInbox.failNext = 409;
    await userEvent.click(
      within(screen.getByRole('toolbar', { name: 'Selected items' })).getByRole('button', {
        name: 'Done',
      }),
    );
    expect(await screen.findByText('Could not mark 3 done')).toBeInTheDocument();
    expect(within(grid()).getByText('Notification 1')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await waitFor(() => {
      expect(posts()).toHaveLength(2);
    });
    expect(posts()[0]?.idempotencyKey).toBe(posts()[1]?.idempotencyKey);
    expect(posts()[0]?.body).toMatchObject({ action: 'done' });
  });
  it('offers resolved snooze times and sends the chosen instant', async () => {
    seedInbox(1);
    await openInbox();
    await screen.findByRole('grid');
    await menu('Notification 1');
    await userEvent.click(await screen.findByRole('menuitem', { name: /Snooze/ }));
    const tomorrow = await screen.findByRole('menuitem', { name: /Tomorrow.*09:00/ });
    const displayed = within(tomorrow).getByText(/09:00/).textContent;
    await userEvent.click(tomorrow);
    await waitFor(() => {
      expect(posts()[0]?.body).toMatchObject({ action: 'snooze' });
    });
    expect(await screen.findByText(`Snoozed until ${displayed}`)).toBeInTheDocument();
  });
  it('marks a selection read and unread in one request each', async () => {
    seedInbox(2);
    await openInbox();
    await screen.findByRole('grid');
    for (const title of ['Notification 1', 'Notification 2'])
      await userEvent.click(within(row(title)).getByRole('checkbox'));
    const bar = screen.getByRole('toolbar', { name: 'Selected items' });
    await userEvent.click(within(bar).getByRole('button', { name: 'Mark read' }));
    await waitFor(() => {
      expect(within(grid()).queryByText('Unread')).toBeNull();
    });
    await userEvent.click(within(bar).getByRole('button', { name: 'Mark unread' }));
    await waitFor(() => {
      expect(within(grid()).getAllByText('Unread')).toHaveLength(2);
    });
    expect(posts().map((r) => r.body)).toMatchObject([{ action: 'seen' }, { action: 'unread' }]);
  });
  it('hides row Done for conditions and disables bulk Done with its reason', async () => {
    await openInbox();
    await screen.findByRole('grid');
    const title = 'Budget is above its threshold';
    expect(row(title)).toHaveTextContent('Ends by itself');
    await menu(title);
    expect(screen.queryByRole('menuitem', { name: 'Done' })).toBeNull();
    await userEvent.keyboard('{Escape}');
    await userEvent.click(within(row(title)).getByRole('checkbox'));
    expect(
      within(screen.getByRole('toolbar')).getByRole('button', { name: 'Done' }),
    ).toBeDisabled();
    expect(screen.getByText('This kind of item ends when its subject changes')).toBeInTheDocument();
  });
  it('states the 200 item cap for Select all in view', async () => {
    seedInbox(1);
    raiseMockItem(inboxUser.id, {
      group_key: 'huge',
      group_count: 201,
      title: 'Large group',
      subject_ref: null,
    });
    inboxServer.use(
      http.get('/api/v1/inbox/items', () =>
        HttpResponse.json({
          items: [
            {
              ...required([...required(mockInbox.items.get(inboxUser.id)).values()][1]),
              group_count: 201,
            },
          ],
          next_cursor: null,
        }),
      ),
    );
    await openInbox();
    await screen.findByRole('grid');
    await userEvent.click(screen.getByRole('checkbox', { name: 'Select all in view' }));
    expect(screen.getByText('Select at most 200 items')).toBeInTheDocument();
    expect(
      within(screen.getByRole('toolbar')).getByRole('button', { name: 'Done' }),
    ).toBeDisabled();
  });
  it('keeps filters in the URL and states the loaded match scope', async () => {
    seedInbox(51);
    const { router } = await openInbox();
    await screen.findByRole('grid');
    await userEvent.click(screen.getByRole('checkbox', { name: 'Unread only' }));
    expect(router.state.location.search).toMatchObject({ unread: true });
    expect(screen.getByText('Matches among the first 50 items')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Load more' }));
    await waitFor(() => expect(grid()).toHaveAttribute('aria-rowcount', '51'));
  });
  it('keeps selected and focused group identity when the representative changes', async () => {
    await openInbox();
    await screen.findByRole('grid');
    const old = row('New reply on T-1 (3)');
    await userEvent.click(within(old).getByRole('checkbox'));
    const main = required(within(old).getAllByRole('gridcell')[1]);
    main.focus();
    await act(async () => {
      raiseMockItem(inboxUser.id, {
        group_key: 'comments.reply:0198f0c0-2000-7000-8000-000000000001',
        title: 'Newest reply',
        created_at: '2026-10-24T16:00:00Z',
      });
      await invalidateInbox();
    });
    await within(grid()).findByText('Newest reply');
    const next = row('Newest reply');
    expect(next).toHaveAttribute('aria-selected', 'true');
    expect(within(next).getAllByRole('gridcell')[1]).toHaveFocus();
  });
  it('changes only the selected snoozed member of a group', async () => {
    const [a, b] = seedInbox(2);
    for (const item of [required(a), required(b)])
      Object.assign(item, {
        group_key: 'same',
        state: 'snoozed',
        snoozed_until: '2026-10-26T09:00:00Z',
      });
    await openInbox('/inbox/snoozed');
    await screen.findByRole('grid');
    await userEvent.click(within(row('Notification 1')).getByRole('checkbox'));
    await userEvent.click(
      within(screen.getByRole('toolbar')).getByRole('button', { name: 'Done' }),
    );
    await waitFor(() => {
      expect(posts()[0]?.body).toMatchObject({ ids: [required(a).id], group_keys: [] });
    });
    expect(within(grid()).getByText('Notification 2')).toBeInTheDocument();
  });
});
describe('Inbox states @SHL-FR-100', () => {
  it('does not reopen the same detail and overwrite explicit unread after refetch @SHL-FR-55', async () => {
    const item = required(seedInbox(1)[0]);
    item.seen_at = '2026-10-24T10:00:00Z';
    await openInbox(`/inbox?item=${item.id}`);
    await screen.findByRole('heading', { level: 2, name: item.title });
    await menu(item.title);
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Mark unread' }));
    await waitFor(() => {
      expect(within(grid()).getByText('Unread')).toBeInTheDocument();
    });
    await new Promise((resolve) => setTimeout(resolve, 1200));
    expect(posts().map((request) => (request.body as { action: string }).action)).toEqual([
      'unread',
    ]);
  });
  it('counts new arrivals only when they match the URL filters @SHL-FR-50', async () => {
    seedInbox(4);
    const { queryClient } = await openInbox('/inbox?class=mention');
    await screen.findByRole('grid');
    fireEvent.scroll(required(grid().parentElement), { target: { scrollTop: 40 } });
    raiseMockItem(inboxUser.id, {
      title: 'Unmatched alert',
      class: 'alert',
      type_id: 'metering.budget_threshold',
      created_at: '2026-10-24T17:00:00Z',
    });
    await act(async () => {
      await invalidateInbox();
      await new Promise((resolve) => setTimeout(resolve, 30));
    });
    expect(
      JSON.stringify(queryClient.getQueryData(listKey('shell', 'inbox', { tab: 'all' }))),
    ).toContain('Unmatched alert');
    expect(screen.queryByRole('button', { name: '1 new' })).toBeNull();
  });
  it('virtualises more than 200 loaded rows with logical row indices @SHL-FR-50', async () => {
    const items = seedInbox(250);
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(400);
    vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(420);
    inboxServer.use(
      http.get('/api/v1/inbox/items', () => HttpResponse.json({ items, next_cursor: null })),
    );
    await openInbox();
    await screen.findByRole('grid');
    expect(grid()).toHaveAttribute('aria-rowcount', '250');
    expect(within(grid()).getAllByRole('row').length).toBeLessThan(250);
    expect(within(grid()).getAllByRole('row')[0]).toHaveAttribute('aria-rowindex', '1');
  });
  it('keeps explicit unread suppressed during continuous visibility across rerenders @SHL-FR-55', async () => {
    const item = required(seedInbox(1)[0]);
    item.seen_at = '2026-10-24T10:00:00Z';
    const options: IntersectionObserverInit[] = [];
    class Observer {
      constructor(
        readonly callback: IntersectionObserverCallback,
        init: IntersectionObserverInit,
      ) {
        options.push(init);
      }
      observe(element: Element) {
        queueMicrotask(() => {
          this.callback(
            [
              {
                target: element,
                isIntersecting: true,
                intersectionRatio: 0.5,
              } as IntersectionObserverEntry,
            ],
            this as unknown as IntersectionObserver,
          );
        });
      }
      unobserve() {}
      disconnect() {}
    }
    vi.stubGlobal('IntersectionObserver', Observer);
    await openInbox();
    await screen.findByRole('grid');
    await menu(item.title);
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Mark unread' }));
    await waitFor(() => {
      expect(within(grid()).getByText('Unread')).toBeInTheDocument();
    });
    await new Promise((resolve) => setTimeout(resolve, 1200));
    expect(posts().map((request) => (request.body as { action: string }).action)).toEqual([
      'unread',
    ]);
    expect(options[0]?.root).toBe(grid().parentElement);
    expect(options[0]?.threshold).toBe(0.5);
  });
  it('shows new arrivals above the visible row without moving focus @SHL-FR-50', async () => {
    seedInbox(4);
    await openInbox();
    await screen.findByRole('grid');
    const scroll = required(grid().parentElement);
    fireEvent.scroll(scroll, { target: { scrollTop: 72 } });
    const cell = required(within(row('Notification 2')).getAllByRole('gridcell')[1]);
    cell.focus();
    raiseMockItem(inboxUser.id, { title: 'Arrived above', created_at: '2026-10-24T17:00:00Z' });
    await act(() => invalidateInbox());
    expect(await screen.findByRole('button', { name: '1 new' })).toBeInTheDocument();
    expect(cell).toHaveFocus();
  });
  it('shows per-tab empty states', async () => {
    seedInbox(0);
    await openInbox('/inbox/needs_action');
    expect(await screen.findByText('Nothing needs you')).toBeInTheDocument();
  });
  it('delays the loading skeleton for 300 ms', async () => {
    mockInbox.delayMs = 600;
    await openInbox();
    expect(screen.queryByText('Loading Inbox…')).toBeNull();
    expect(await screen.findByText('Loading Inbox…')).toBeInTheDocument();
    await screen.findByRole('grid');
  });
  it('replaces stale rows and detail on failed refetch, then retries', async () => {
    const [item] = seedInbox(1);
    await openInbox(`/inbox?item=${required(item).id}`);
    await screen.findByRole('grid');
    inboxServer.use(http.get('/api/v1/inbox/items', () => HttpResponse.json({}, { status: 503 })));
    await act(() => invalidateInbox());
    expect(await screen.findByText('Could not load Inbox')).toBeInTheDocument();
    expect(screen.queryByRole('grid')).toBeNull();
    expect(screen.queryByRole('heading', { level: 2, name: 'Notification 1' })).toBeNull();
    inboxServer.resetHandlers();
    await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await screen.findByRole('grid');
  });
  it('removes revoked rows and shows no longer in after resync graph_changed', async () => {
    const item = required(seedInbox(1)[0]);
    const { layer, queryClient } = await openInbox(`/inbox?item=${item.id}`);
    await screen.findByRole('grid');
    const socket = createMockRealtimeServer();
    const client = new RealtimeClient({
      url: 'ws://localhost/api/v1/ws',
      client: 'web/test',
      WebSocket: socket.WebSocket,
      onlineTarget: new EventTarget(),
      visibilityTarget: new EventTarget(),
    });
    const attachment = attachToQueryClient(queryClient, client, registryFromLayer(layer), {
      invalidate: (filters) => layer.readEpochs.invalidate(filters),
    });
    client.connect();
    try {
      await waitFor(() => {
        expect(socket.framesOf('hello').length).toBeGreaterThan(0);
      });
      required(mockInbox.items.get(inboxUser.id)).clear();
      act(() => {
        socket.emit({ t: 'resync', reason: 'graph_changed' });
      });
      expect(await screen.findByText('This item is no longer in All')).toBeInTheDocument();
      expect(screen.queryByText('Notification 1')).toBeNull();
    } finally {
      attachment.detach();
      client.stop();
    }
  });
  it('collects unobserved Inbox queries after unmount', async () => {
    const { unmount, queryClient } = await openInbox();
    await screen.findByRole('grid');
    unmount();
    await waitFor(() => {
      expect(queryClient.getQueryState(listKey('shell', 'inbox', { tab: 'all' }))).toBeUndefined();
      expect(
        queryClient.getQueryState(auxKey('shell', 'inbox', { view: 'counts' })),
      ).toBeUndefined();
    });
  });
  it.each(['all', 'needs_action', 'mentions', 'review', 'done', 'snoozed'])(
    'axe on %s @SHL-FR-50',
    async (tab) => {
      const { container } = await openInbox(`/inbox/${tab}`);
      await screen.findByRole(tab === 'review' ? 'list' : 'grid', {
        name: tab === 'review' ? 'Review proposals' : 'Inbox items',
      });
      expect(await runAxe(container)).toEqual([]);
    },
  );
  it('discards a pre-generation response while refetching current data', async () => {
    const [item] = seedInbox(1);
    let reads = 0;
    let release!: () => void;
    const gate = new Promise<void>((r) => {
      release = r;
    });
    inboxServer.use(
      http.get('/api/v1/inbox/items', async () => {
        reads++;
        if (reads === 1) {
          await gate;
          return HttpResponse.json({ items: [item], next_cursor: null });
        }
        return HttpResponse.json({ items: [], next_cursor: null });
      }),
    );
    const { layer } = await openInbox();
    await waitFor(() => {
      expect(reads).toBe(1);
    });
    layer.generation.advance();
    release();
    expect(await screen.findByText('You’re all caught up')).toBeInTheDocument();
    expect(screen.queryByText('Notification 1')).toBeNull();
  });
  it('a late successful batch cannot restore rows or keep an overlay across a generation change', async () => {
    seedInbox(1);
    const { layer } = await openInbox();
    await screen.findByRole('grid');
    inboxServer.use(
      http.post('/api/v1/inbox/items\\:batchUpdate', async () => {
        await delay(200);
        return HttpResponse.json({ items: [{ title: 'Response only' }] });
      }),
    );
    await menu('Notification 1');
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Done' }));
    required(mockInbox.items.get(inboxUser.id)).clear();
    layer.generation.advance();
    await act(() => invalidateInbox());
    await screen.findByText('You’re all caught up');
    await new Promise((r) => setTimeout(r, 250));
    expect(screen.queryByText('Response only')).toBeNull();
    expect(screen.queryByText('Notification 1')).toBeNull();
  });
});
