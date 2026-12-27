import { screen, within } from '@testing-library/react';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { inboxServer, openInbox, required, seedInbox, setupInboxTests } from '@/test/inbox-app';
import { mockPhone } from '@/test/phone';

setupInboxTests();
let restore: () => void;
beforeEach(() => {
  restore = mockPhone();
});
afterEach(() => {
  restore();
  vi.restoreAllMocks();
});

describe('Inbox virtual rows on a phone (OS3e)', () => {
  it('positions rows every 48 px, the height each row renders at', async () => {
    const items = seedInbox(250);
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(400);
    vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(420);
    inboxServer.use(
      http.get('/api/v1/inbox/items', () => HttpResponse.json({ items, next_cursor: null })),
    );
    await openInbox();
    const grid = await screen.findByRole('grid', { name: 'Inbox items' });
    const rows = within(grid).getAllByRole('row');
    expect(rows.length).toBeLessThan(250);
    expect(required(rows[0]).style.height).toBe('48px');
    expect(required(rows[1]).style.top).toBe('48px');
  });
});
