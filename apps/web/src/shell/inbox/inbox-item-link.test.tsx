import { required } from '@/test/inbox-app';
import { act, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { delay, http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { mockInbox, raiseMockItem } from '@/mocks/inbox';
import { inboxServer, inboxUser, openInbox, seedInbox, setupInboxTests } from '@/test/inbox-app';
import { invalidateInbox } from './api';
setupInboxTests();
describe('Inbox item links @SHL-FR-50 @SHL-FR-52', () => {
  it('finds a cold item on the third page with limit=200', async () => {
    const items = seedInbox(450),
      target = required(items[420]);
    const limits: string[] = [];
    inboxServer.events.on('request:start', ({ request }) => {
      if (new URL(request.url).pathname === '/api/v1/inbox/items')
        limits.push(required(new URL(request.url).searchParams.get('limit')));
    });
    await openInbox(`/inbox?item=${target.id}`);
    expect(
      await screen.findByRole('heading', { level: 2, name: target.title }),
    ).toBeInTheDocument();
    expect(limits.length).toBeGreaterThanOrEqual(3);
    expect(limits.every((limit) => limit === '200')).toBe(true);
    inboxServer.events.removeAllListeners('request:start');
  });
  it('states the first 1,000 scope and Keep looking finds the item beyond it', async () => {
    const target = required(seedInbox(1050)[1040]);
    await openInbox(`/inbox?item=${target.id}`);
    expect(
      await screen.findByText('Not found in the first 1,000 items of All'),
    ).toBeInTheDocument();
    expect(screen.queryByText('This item is no longer in All')).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Keep looking' }));
    expect(
      await screen.findByRole('heading', { level: 2, name: target.title }),
    ).toBeInTheDocument();
  });
  it('says no longer in only when the tab is exhausted and links to All and Done', async () => {
    const target = required(seedInbox(250)[249]);
    target.state = 'done';
    await openInbox(`/inbox/mentions?item=${target.id}`);
    expect(await screen.findByText('This item is no longer in Mentions')).toBeInTheDocument();
    expect(screen.getByRole('link', { name: 'Look in All' })).toHaveAttribute(
      'href',
      expect.stringContaining('/inbox/all'),
    );
    expect(screen.getByRole('link', { name: 'Look in Done' })).toHaveAttribute(
      'href',
      expect.stringContaining('/inbox/done'),
    );
  });
  it('replaces an old representative by group without adding history', async () => {
    seedInbox(0);
    const old = raiseMockItem(inboxUser.id, { group_key: 'thread', title: 'Old representative' });
    const { router } = await openInbox(`/inbox?item=${old.id}&group=thread`);
    await screen.findByRole('heading', { level: 2, name: 'Old representative' });
    const history = router.history.length;
    let next!: ReturnType<typeof raiseMockItem>;
    await act(async () => {
      next = raiseMockItem(inboxUser.id, {
        group_key: 'thread',
        title: 'New representative',
        created_at: new Date(Date.now() + 1000).toISOString(),
      });
      await invalidateInbox();
    });
    expect(
      await screen.findByRole('heading', { level: 2, name: 'New representative' }),
    ).toBeInTheDocument();
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ item: next.id, group: 'thread' });
    });
    expect(router.history.length).toBe(history);
    expect(mockInbox.items.get(inboxUser.id)?.has(old.id)).toBe(true);
  });
  it('shows Looking for the item while additional pages are pending', async () => {
    const items = seedInbox(220),
      target = required(items[210]);
    let reads = 0;
    inboxServer.use(
      http.get('/api/v1/inbox/items', async ({ request }) => {
        reads++;
        const next = new URL(request.url).searchParams.has('cursor');
        if (next) await delay(150);
        return HttpResponse.json({
          items: next ? items.slice(200) : items.slice(0, 200),
          next_cursor: next ? null : 'next',
        });
      }),
    );
    await openInbox(`/inbox?item=${target.id}`);
    await waitFor(() => {
      expect(reads).toBe(2);
    });
    expect(screen.getByText('Looking for the item…')).toBeInTheDocument();
    expect(
      await screen.findByRole('heading', { level: 2, name: target.title }),
    ).toBeInTheDocument();
  });
});
