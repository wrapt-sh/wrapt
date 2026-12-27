import { required } from '@/test/inbox-app';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { mockViews } from '@/mocks/views';
import { inboxServer, openInbox, setupInboxTests } from '@/test/inbox-app';
setupInboxTests();
async function save(name = 'My unread') {
  await userEvent.click(screen.getByRole('button', { name: 'Saved views' }));
  await userEvent.click(await screen.findByRole('menuitem', { name: 'Save current view' }));
  const dialog = await screen.findByRole('dialog');
  await userEvent.type(within(dialog).getByLabelText('Name'), name);
  await userEvent.click(within(dialog).getByRole('button', { name: 'Save view' }));
  await waitFor(() => {
    expect(screen.queryByRole('dialog')).toBeNull();
  });
}
describe('saved views @SHL-FR-50 @SHL-FR-57', () => {
  it('saves filters and tab, applies, renames and deletes with If-Match', async () => {
    const writes: {
      method: string;
      match: string | null;
      body: unknown;
    }[] = [];
    inboxServer.events.on('request:start', async ({ request }) => {
      if (request.method !== 'GET' && new URL(request.url).pathname.startsWith('/api/v1/views'))
        writes.push({
          method: request.method,
          match: request.headers.get('If-Match'),
          body: request.method === 'DELETE' ? null : await request.clone().json(),
        });
    });
    const { router } = await openInbox('/inbox/mentions?unread=true');
    await screen.findByRole('grid');
    await save();
    const saved = required([...mockViews.items.values()][0]);
    expect(saved.query).toEqual({ filter: { and: [{ field: 'seen_at', op: 'is_null' }] } });
    expect(saved.layout).toEqual({ tab: 'mentions' });
    await userEvent.click(screen.getByRole('checkbox', { name: 'Unread only' }));
    await userEvent.click(screen.getByRole('button', { name: 'Saved views' }));
    await userEvent.click(await screen.findByRole('menuitem', { name: 'My unread' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ unread: true, view: saved.id });
    });
    await userEvent.click(screen.getByRole('button', { name: 'Saved views' }));
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Rename My unread' }));
    let dialog = await screen.findByRole('dialog');
    const name = within(dialog).getByLabelText('Name');
    await userEvent.clear(name);
    await userEvent.type(name, 'Renamed view');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Rename view' }));
    await waitFor(() => {
      expect(mockViews.items.get(saved.id)?.name).toBe('Renamed view');
    });
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    await userEvent.click(screen.getByRole('button', { name: 'Saved views' }));
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Delete Renamed view' }));
    dialog = await screen.findByRole('dialog');
    expect(mockViews.items.has(saved.id)).toBe(true);
    await userEvent.click(within(dialog).getByRole('button', { name: 'Delete view' }));
    await waitFor(() => {
      expect(mockViews.items.size).toBe(0);
    });
    expect(writes.map((w) => [w.method, w.match])).toEqual([
      ['POST', null],
      ['PATCH', '"1"'],
      ['DELETE', '"2"'],
    ]);
    inboxServer.events.removeAllListeners('request:start');
  });
  it.each(['member', 'admin'] as const)('offers Share with the team for %s', async (role) => {
    await openInbox('/inbox', role);
    await screen.findByRole('grid');
    await userEvent.click(screen.getByRole('button', { name: 'Saved views' }));
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Save current view' }));
    expect(
      await screen.findByRole('checkbox', { name: 'Share with the team' }),
    ).toBeInTheDocument();
  });
  it('never offers team sharing to guests', async () => {
    await openInbox('/inbox', 'guest');
    await screen.findByRole('grid');
    await userEvent.click(screen.getByRole('button', { name: 'Saved views' }));
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Save current view' }));
    await screen.findByRole('dialog');
    expect(screen.queryByRole('checkbox', { name: 'Share with the team' })).toBeNull();
  });
  it('refetches after 412 and keeps the name for retry', async () => {
    await openInbox();
    await screen.findByRole('grid');
    await save();
    let reads = 0;
    inboxServer.events.on('request:start', ({ request }) => {
      if (request.method === 'GET' && new URL(request.url).pathname === '/api/v1/views') reads++;
    });
    inboxServer.use(
      http.patch('/api/v1/views/:id', () =>
        HttpResponse.json({ title: 'Changed', status: 412 }, { status: 412 }),
      ),
    );
    await userEvent.click(screen.getByRole('button', { name: 'Saved views' }));
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Rename My unread' }));
    await userEvent.click(
      within(await screen.findByRole('dialog')).getByRole('button', { name: 'Rename view' }),
    );
    expect(await screen.findByText('This view changed. Try again')).toBeInTheDocument();
    expect(screen.getByLabelText('Name')).toHaveValue('My unread');
    expect(reads).toBeGreaterThan(0);
    inboxServer.events.removeAllListeners('request:start');
  });
});
