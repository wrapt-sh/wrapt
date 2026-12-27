import { screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { inboxServer, openInbox, seedInbox, setupInboxTests } from '@/test/inbox-app';
setupInboxTests();
describe('unresolved Markdown chips @SHL-FR-52', () => {
  it('renders only refs and author labels, with non-interactive mentions and no resolve requests', async () => {
    const item = seedInbox(1)[0];
    if (!item) throw new Error('Missing fixture');
    item.body_md = '[[T-1]] and [[T-2|the task]] for @tom';
    const requests: string[] = [];
    inboxServer.events.on('request:start', ({ request }) => {
      requests.push(new URL(request.url).pathname);
    });
    await openInbox(`/inbox?item=${item.id}`);
    await screen.findByRole('heading', { level: 2, name: item.title });
    // The renderer is a lazy chunk: the links appear once it has loaded.
    expect(await screen.findByRole('link', { name: 'T-2 the task' })).toHaveAttribute(
      'href',
      '/r/T-2',
    );
    const mention = screen.getByText('@tom');
    expect(mention.closest('a,button')).toBeNull();
    expect(requests.filter((path) => path.includes('refs') || path.includes('/tasks/'))).toEqual(
      [],
    );
    inboxServer.events.removeAllListeners('request:start');
  });
});
