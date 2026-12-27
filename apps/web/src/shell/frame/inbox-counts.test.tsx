import { act, screen, waitFor, within } from '@testing-library/react';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { inboxServer, openInbox, seedInbox, setupInboxTests } from '@/test/inbox-app';
import { invalidateInbox } from '@/shell/inbox/api';
setupInboxTests();
describe('Inbox frame counts @SHL-FR-50 @SHL-FR-56', () => {
  it('shares one counts query across badge, title and tabs with readable labels', async () => {
    let reads = 0;
    inboxServer.use(
      http.get('/api/v1/inbox/counts', () => {
        reads++;
        return HttpResponse.json({
          all: 8,
          needs_action: 4,
          mentions: 3,
          review: 1,
          done: 2,
          snoozed: 1,
          unread: 3,
        });
      }),
    );
    await openInbox();
    const badge = await screen.findByRole('link', { name: 'Inbox, 3 unread' });
    expect(within(badge).getByText('3')).toBeVisible();
    await waitFor(() => {
      expect(document.title).toBe('(3) Inbox · Wrapt');
    });
    const tabs = screen.getByRole('navigation', { name: 'Inbox sections' });
    for (const [name, n] of [
      ['All', 8],
      ['Needs action', 4],
      ['Mentions', 3],
      ['Review', 1],
      ['Done', 2],
      ['Snoozed', 1],
    ] as const)
      expect(within(tabs).getByRole('link', { name: `${name} ${String(n)}` })).toBeInTheDocument();
    expect(within(tabs).getByRole('link', { name: 'Needs action 4' })).toHaveAttribute(
      'data-actionable',
      'true',
    );
    expect(reads).toBe(1);
  });
  it('uses plain Inbox and removes the title prefix when unread becomes zero', async () => {
    seedInbox(0);
    await openInbox();
    expect(await screen.findByRole('link', { name: 'Inbox' })).toBeInTheDocument();
    await waitFor(() => {
      expect(document.title).toBe('Inbox · Wrapt');
    });
  });
  it('silently hides failed counts including a failed refetch', async () => {
    seedInbox(3);
    await openInbox();
    await screen.findByRole('link', { name: 'Inbox, 3 unread' });
    inboxServer.use(http.get('/api/v1/inbox/counts', () => HttpResponse.json({}, { status: 503 })));
    await act(() => invalidateInbox());
    expect(await screen.findByRole('link', { name: 'Inbox' })).toBeInTheDocument();
    expect(document.title).toBe('Inbox · Wrapt');
    expect(screen.queryByRole('alert')).toBeNull();
  });
});
