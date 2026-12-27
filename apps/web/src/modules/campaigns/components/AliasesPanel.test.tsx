import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { BASE } from './lead-test-kit';
import { problem } from './page-test-kit';
import {
  installServer,
  makeCampaign,
  renderWithQuery,
  requestsTo,
  respondWith,
  type Seen,
} from './test-kit';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.sdkMock(await importOriginal<Record<string, unknown>>());
});

const { AliasesPanel } = await import('./AliasesPanel');

installServer();
afterEach(cleanup);

const campaign = makeCampaign('MC-1');
const SOFIA = { id: 'u-sofia', name: 'Sofia Reyes', handle: '@sreyes' };
const ALIASES = [{ answer: 'dev weekly', created_at: '2026-10-05T10:00:00Z', created_by: SOFIA }];
const QUEUE = [
  {
    answer: 'a podcast',
    count: 4,
    first_seen: '2026-10-08T10:00:00Z',
    last_seen: '2026-10-18T10:00:00Z',
  },
  {
    answer: 'my cto',
    count: 1,
    first_seen: '2026-10-09T10:00:00Z',
    last_seen: '2026-10-10T10:00:00Z',
  },
];

/** Serves the two reads; `write` answers anything else. */
const serve = (
  write: (request: Seen) => { status?: number; body?: unknown } = () => ({ body: {} }),
) => {
  respondWith((request) => {
    if (request.method === 'GET' && request.path === `${BASE}/aliases`) return { body: ALIASES };
    if (request.method === 'GET' && request.path === '/api/v1/campaigns/unmapped-answers')
      return { body: QUEUE };
    return write(request);
  });
};

describe('AliasesPanel', () => {
  it('lists the aliases of this campaign with who added them', async () => {
    serve();
    renderWithQuery(<AliasesPanel campaign={campaign} editable />);
    const list = within(await screen.findByRole('list', { name: 'Mapped answers' }));
    expect(list.getByText('dev weekly')).toBeTruthy();
    expect(list.getByText(/Sofia Reyes, /)).toBeTruthy();
  });

  it('adds an alias and clears the box', async () => {
    serve(() => ({ status: 201, body: ALIASES[0] }));
    renderWithQuery(<AliasesPanel campaign={campaign} editable />);
    const user = userEvent.setup();
    const box = await screen.findByRole('textbox', { name: 'New alias' });
    expect(screen.getByRole<HTMLButtonElement>('button', { name: 'Add alias' }).disabled).toBe(
      true,
    );
    await user.type(box, ' Dev Weekly newsletter ');
    await user.click(screen.getByRole('button', { name: 'Add alias' }));
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}/aliases`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}/aliases`)[0]?.body).toEqual({
      answer: 'Dev Weekly newsletter',
    });
    await waitFor(() => {
      expect((box as HTMLInputElement).value).toBe('');
    });
  });

  it('removes an alias by its normalised answer', async () => {
    serve(() => ({ body: {} }));
    renderWithQuery(<AliasesPanel campaign={campaign} editable />);
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Remove the alias dev weekly' }));
    await waitFor(() => {
      expect(requestsTo('DELETE', `${BASE}/aliases/dev%20weekly`)).toHaveLength(1);
    });
  });

  it('shows an alias conflict as text', async () => {
    serve(() => problem(409, 'campaigns.alias_conflict'));
    renderWithQuery(<AliasesPanel campaign={campaign} editable />);
    const user = userEvent.setup();
    await user.type(await screen.findByRole('textbox', { name: 'New alias' }), 'a podcast');
    await user.click(screen.getByRole('button', { name: 'Add alias' }));
    expect((await screen.findByRole('alert')).textContent).toBe(
      'That answer already belongs to another campaign.',
    );
  });

  it('maps a queued answer to this campaign', async () => {
    serve(() => ({ status: 201, body: ALIASES[0] }));
    renderWithQuery(<AliasesPanel campaign={campaign} editable />);
    const user = userEvent.setup();
    const queue = within(await screen.findByRole('table', { name: 'Unmapped answers' }));
    expect(await queue.findByText('a podcast')).toBeTruthy();
    expect(queue.getByText('4')).toBeTruthy();
    await user.click(queue.getByRole('button', { name: 'Map a podcast to MC-1' }));
    await waitFor(() => {
      expect(requestsTo('POST', '/api/v1/campaigns/unmapped-answers:map')).toHaveLength(1);
    });
    expect(requestsTo('POST', '/api/v1/campaigns/unmapped-answers:map')[0]?.body).toEqual({
      answer: 'a podcast',
      campaign: 'MC-1',
    });
  });

  it('dismisses a queued answer', async () => {
    serve(() => ({ body: {} }));
    renderWithQuery(<AliasesPanel campaign={campaign} editable />);
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Dismiss my cto' }));
    await waitFor(() => {
      expect(requestsTo('POST', '/api/v1/campaigns/unmapped-answers:dismiss')).toHaveLength(1);
    });
    expect(requestsTo('POST', '/api/v1/campaigns/unmapped-answers:dismiss')[0]?.body).toEqual({
      answer: 'my cto',
    });
  });

  it('shows a reader the aliases only: no queue read, no buttons', async () => {
    serve();
    renderWithQuery(<AliasesPanel campaign={campaign} editable={false} />);
    await screen.findByText('dev weekly');
    expect(screen.queryByRole('button', { name: /Remove the alias/ })).toBeNull();
    expect(screen.queryByRole('textbox', { name: 'New alias' })).toBeNull();
    expect(screen.queryByRole('table', { name: 'Unmapped answers' })).toBeNull();
    expect(requestsTo('GET', '/api/v1/campaigns/unmapped-answers')).toHaveLength(0);
  });
});
