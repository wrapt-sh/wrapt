import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { attachToQueryClient, RealtimeClient } from '@wrapt/api-client/realtime';
import { delay, http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { registryFromLayer } from '@/data/realtime';
import { resetMockInbox } from '@/mocks/inbox';
import { emitNotify, subIdsFor, wsHandlers } from '@/mocks/realtime';
import { mockReview, resetMockReview } from '@/mocks/review';
import { resetMockTasks } from '@/mocks/tasks';
import { runAxe } from '@/test/axe';
import { inboxServer, openInbox, required, setupInboxTests } from '@/test/inbox-app';
import { invalidateReview, type Proposal } from './api';
import { fullTime, relativeTime } from '@/shell/inbox/time';

setupInboxTests();
beforeEach(() => {
  resetMockTasks();
  resetMockInbox();
  resetMockReview();
});
afterEach(() => {
  vi.restoreAllMocks();
});
const list = () => screen.getByRole('list', { name: 'Review proposals' });
const link = (key: string) =>
  within(list()).getByRole('link', { name: new RegExp(`^Open ${key}:`) });
const row = (key: string) => required(link(key).closest<HTMLElement>('[data-proposal-key]'));
const requests = () => mockReview.requests.filter((r) => r.path === '/api/v1/review/proposals');

function seed(count: number) {
  const template = required(mockReview.items.get('PC-1'));
  return Array.from({ length: count }, (_, index) => {
    const key = `PC-${String(index + 20)}`;
    const proposal: Proposal = {
      ...structuredClone(template),
      key,
      ref: key,
      id: `0198f0c0-4000-7000-8000-${String(index + 20).padStart(12, '0')}`,
      created_at: new Date(Date.parse(template.created_at) - (index + 20) * 60_000).toISOString(),
      rationale_md: `Seeded proposal ${String(index + 1)}`,
    };
    mockReview.items.set(key, proposal);
    return proposal;
  });
}
async function choose(name: string, option: string) {
  await userEvent.click(screen.getByRole('combobox', { name }));
  await userEvent.click(await screen.findByRole('option', { name: option }));
}

describe('Review queue @SHL-FR-60', () => {
  it('marks the selected row aria-current for a UUID item', async () => {
    const { id } = required(mockReview.items.get('PC-1'));
    await openInbox(`/inbox/review?item=${id}`);
    await screen.findByRole('list', { name: 'Review proposals' });
    expect(link('PC-1')).toHaveAttribute('aria-current', 'true');
    expect(within(list()).getAllByRole('link', { current: true })).toHaveLength(1);
  });

  it('says in the row that a plugin proposed it', async () => {
    const proposal = required(mockReview.items.get('PC-1'));
    proposal.proposer = {
      type: 'integration',
      user_id: proposal.proposer.user_id,
      integration: 'plugin:tasks',
    };
    await openInbox('/inbox/review');
    await screen.findByRole('list', { name: 'Review proposals' });
    expect(row('PC-1')).toHaveTextContent(/Tasks plugin for \w/);
  });

  it('preserves the server order of timestamps with mixed fractional precision', async () => {
    const newer = required(mockReview.items.get('PC-1'));
    const older = required(mockReview.items.get('PC-3'));
    newer.created_at = '2026-10-24T09:00:00.12Z';
    older.created_at = '2026-10-24T09:00:00.1Z';
    mockReview.items.clear();
    mockReview.items.set(newer.key, newer);
    mockReview.items.set(older.key, older);
    await openInbox('/inbox/review');
    await screen.findByRole('list', { name: 'Review proposals' });
    expect(
      within(list())
        .getAllByRole('listitem')
        .map((item) => item.dataset.proposalKey),
    ).toEqual(['PC-1', 'PC-3']);
  });

  it('dispatches Review to proposals and keeps every other Inbox tab on the item grid @SHL-FR-50', async () => {
    const app = await openInbox('/inbox/review');
    await screen.findByRole('list', { name: 'Review proposals' });
    expect(screen.queryByRole('grid', { name: 'Inbox items' })).toBeNull();
    for (const tab of ['all', 'needs_action', 'mentions', 'done', 'snoozed']) {
      await act(() => app.router.navigate({ to: '/inbox/$tab', params: { tab } }));
      await screen.findByRole('grid', { name: 'Inbox items' });
      expect(screen.queryByRole('list', { name: 'Review proposals' })).toBeNull();
    }
  });

  it('requests exactly the default filters and renders target, summary, attribution, confidence and age @SHL-FR-60', async () => {
    const { container } = await openInbox('/inbox/review');
    await screen.findByRole('list', { name: 'Review proposals' });
    const params = new URLSearchParams(required(requests()[0]).query);
    expect(params.get('limit')).toBe('50');
    params.delete('limit');
    expect(params.toString()).toBe('reviewer=me&state=pending');
    expect(within(list()).getAllByRole('listitem')).toHaveLength(4);
    expect(row('PC-1')).toHaveTextContent('Clarify the task title');
    expect(within(row('PC-1')).getByRole('link', { name: 'T-1' })).toHaveAttribute(
      'href',
      '/r/T-1',
    );
    expect(within(row('PC-1')).getByRole('img', { name: /Claude/ })).toBeInTheDocument();
    expect(row('PC-1')).toHaveTextContent('AI-generated');
    expect(row('PC-1')).toHaveTextContent('TH-7');
    expect(row('PC-1')).toHaveTextContent('for Maya Lind');
    expect(row('PC-1')).toHaveTextContent('82%');
    const proposal = required(mockReview.items.get('PC-1'));
    expect(within(row('PC-1')).getByTitle(fullTime(proposal.created_at))).toHaveTextContent(
      relativeTime(proposal.created_at),
    );
    expect(row('PC-3')).toHaveTextContent('New entity');
    expect(row('PC-3')).toHaveTextContent('tasks.create');
    expect(await runAxe(container)).toEqual([]);
  });

  it('groups sources in newest-first order with counts and People for human proposals @SHL-FR-60', async () => {
    await openInbox('/inbox/review');
    await screen.findByRole('list', { name: 'Review proposals' });
    expect(
      within(list())
        .getAllByRole('heading', { level: 3 })
        .map((h) => h.textContent),
    ).toEqual(['TH-72 proposals', 'TH-81 proposal', 'People1 proposal']);
    expect(
      within(list())
        .getAllByRole('link', { name: /^Open PC-/ })
        .map((a) => a.closest<HTMLElement>('[data-proposal-key]')?.dataset.proposalKey),
    ).toEqual(['PC-1', 'PC-3', 'PC-2', 'PC-8']);
    expect(row('PC-8')).toHaveTextContent('Maya Lind');
  });

  it('changes scope and state in the URL and request, with removable chips that preserve item @SHL-FR-60', async () => {
    const app = await openInbox('/inbox/review?item=PC-1');
    await screen.findByRole('list', { name: 'Review proposals' });
    await choose('Scope', 'All I can see');
    await waitFor(() => expect(link('PC-11')).toBeInTheDocument());
    expect(app.router.state.location.search).toMatchObject({ scope: 'all', item: 'PC-1' });
    expect(required(requests().at(-1)).query.has('reviewer')).toBe(false);
    await choose('State', 'Applied automatically');
    await waitFor(() => expect(link('PC-9')).toBeInTheDocument());
    expect(row('PC-9')).toHaveTextContent('Applied automatically');
    expect(required(requests().at(-1)).query.get('state')).toBe('auto_applied');
    await userEvent.click(screen.getByRole('button', { name: 'Remove state filter' }));
    await waitFor(() => expect(link('PC-1')).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: 'Remove scope filter' }));
    await waitFor(() => {
      expect(within(list()).queryByRole('link', { name: /^Open PC-11:/ })).toBeNull();
    });
    expect(app.router.state.location.search).toEqual({ item: 'PC-1' });
    await choose('State', 'Any state');
    await waitFor(() => {
      expect(required(requests().at(-1)).query.has('state')).toBe(false);
    });
    expect(app.router.state.location.search).toMatchObject({ state: 'any', item: 'PC-1' });
  });

  it.each([
    ['Kind', 'tasks.edit', 'kind', 'tasks.edit'],
    ['Target', 't-1', 'target', 'T-1'],
    ['Agent run', 'th-7', 'source', 'TH-7'],
    ['Agent run', 'user', 'source', 'user'],
    ['Agent run', 'l-3/RUN-42', 'source', 'L-3/run-42'],
  ])(
    'applies %s, canonicalises refs and removes its chip @SHL-FR-60',
    async (label, value, param, expected) => {
      const app = await openInbox('/inbox/review?item=PC-1');
      await screen.findByRole('list', { name: 'Review proposals' });
      await userEvent.click(screen.getByRole('button', { name: 'Filters' }));
      await userEvent.type(await screen.findByRole('textbox', { name: label }), value);
      await userEvent.keyboard('{Enter}');
      await waitFor(() => {
        expect(required(requests().at(-1)).query.get(param)).toBe(expected);
      });
      expect(app.router.state.location.search).toMatchObject({ [param]: expected, item: 'PC-1' });
      await userEvent.click(screen.getByRole('button', { name: `Remove ${param} filter` }));
      await waitFor(() => {
        expect(app.router.state.location.search).toEqual({ item: 'PC-1' });
      });
    },
  );

  it.each([
    ['Kind', 'not-a-kind'],
    ['Target', 'not a ref'],
    ['Agent run', 'not a ref'],
  ])(
    'rejects invalid %s without applying any draft or sending a request @SHL-FR-60',
    async (label, value) => {
      const app = await openInbox('/inbox/review');
      await screen.findByRole('list', { name: 'Review proposals' });
      const count = requests().length;
      await userEvent.click(screen.getByRole('button', { name: 'Filters' }));
      const input = await screen.findByRole('textbox', { name: label });
      await userEvent.type(input, value);
      await userEvent.click(screen.getByRole('button', { name: 'Apply' }));
      expect(input).toHaveAttribute('aria-invalid', 'true');
      expect(await screen.findByText(/Enter a valid/)).toBeInTheDocument();
      expect(requests()).toHaveLength(count);
      expect(app.router.state.location.search).toEqual({});
    },
  );

  it('ignores test=1, never requests test proposals and never renders PC-6 @SHL-FR-57', async () => {
    await openInbox('/inbox/review?test=1&state=any&scope=all');
    await screen.findByRole('list', { name: 'Review proposals' });
    expect(requests().every((r) => !r.query.has('test'))).toBe(true);
    expect(within(list()).queryByRole('link', { name: /^Open PC-6:/ })).toBeNull();
  });

  it('filters loaded proposals by loop without a server parameter and removes the loop chip @SHL-FR-60', async () => {
    const app = await openInbox('/inbox/review?loop=TH-7&item=PC-2');
    await screen.findByRole('list', { name: 'Review proposals' });
    expect(within(list()).getAllByRole('listitem')).toHaveLength(2);
    expect(screen.getByText('Filtering loaded proposals')).toBeInTheDocument();
    expect(required(requests()[0]).query.has('loop')).toBe(false);
    expect(await screen.findByRole('heading', { name: 'PC-2', level: 2 })).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Remove loop filter' }));
    await waitFor(() => {
      expect(within(list()).getAllByRole('listitem')).toHaveLength(4);
    });
    expect(app.router.state.location.search).toEqual({ item: 'PC-2' });
  });

  it('announces arrivals from user:me above a scrolled row and preserves selection and focus @SHL-FR-56', async () => {
    inboxServer.use(...wsHandlers);
    const app = await openInbox('/inbox/review?item=PC-1');
    await screen.findByRole('list', { name: 'Review proposals' });
    const client = new RealtimeClient({
      url: `${location.origin.replace(/^http/, 'ws')}/api/v1/ws`,
      client: 'web/test',
      WebSocket,
      onlineTarget: new EventTarget(),
      visibilityTarget: new EventTarget(),
    });
    const attachment = attachToQueryClient(app.queryClient, client, registryFromLayer(app.layer), {
      invalidate: (filters) => app.layer.readEpochs.invalidate(filters),
    });
    client.connect();
    try {
      await waitFor(() => {
        expect(subIdsFor('user:me').length).toBeGreaterThan(0);
      });
      await waitFor(() => {
        expect(app.queryClient.isFetching()).toBe(0);
      });
      fireEvent.scroll(required(list().parentElement), { target: { scrollTop: 180 } });
      link('PC-3').focus();
      const proposal = required(seed(1)[0]);
      proposal.created_at = '2026-10-24T12:00:00Z';
      act(() => {
        emitNotify('user:me', { kind: 'review.proposal.created' });
      });
      expect(await screen.findByRole('button', { name: '1 new' })).toBeInTheDocument();
      expect(link(proposal.key)).toBeInTheDocument();
      expect(link('PC-3')).toHaveFocus();
      expect(link('PC-1')).toHaveAttribute('aria-current', 'true');
      expect(app.router.state.location.search.item).toBe('PC-1');
      const scroll = vi.fn();
      required(list().parentElement).scrollTo = scroll;
      await userEvent.click(screen.getByRole('button', { name: '1 new' }));
      expect(scroll).toHaveBeenCalledWith({ top: 0 });
      expect(screen.queryByRole('button', { name: '1 new' })).toBeNull();
    } finally {
      attachment.detach();
      client.stop();
    }
  });

  it('appends a real cursor page with Load more @SHL-FR-60', async () => {
    seed(60);
    await openInbox('/inbox/review');
    await waitFor(() => {
      expect(within(list()).getAllByRole('listitem')).toHaveLength(50);
    });
    await userEvent.click(screen.getByRole('button', { name: 'Load more' }));
    await waitFor(() => {
      expect(within(list()).getAllByRole('listitem')).toHaveLength(64);
    });
    expect(required(requests().at(-1)).query.has('cursor')).toBe(true);
    expect(screen.queryByRole('button', { name: 'Load more' })).toBeNull();
  });

  it('keeps Load more when a loop only matches a later loaded page @SHL-FR-60', async () => {
    const proposals = seed(60);
    required(proposals.at(-1)).source_ref = 'L-3/run-42';
    await openInbox('/inbox/review?loop=L-3');
    await screen.findByText('No proposals match these filters');
    await userEvent.click(screen.getByRole('button', { name: 'Load more' }));
    await waitFor(() => {
      expect(within(list()).getAllByRole('listitem')).toHaveLength(1);
    });
    expect(link('PC-79')).toBeInTheDocument();
    expect(screen.getByText('Filtering loaded proposals')).toBeInTheDocument();
  });

  it('retains a Load more request interrupted by a live refetch @SHL-FR-56', async () => {
    seed(110);
    const app = await openInbox('/inbox/review');
    await screen.findByRole('list', { name: 'Review proposals' });
    await waitFor(() => {
      expect(app.queryClient.isFetching()).toBe(0);
    });
    mockReview.delayMs = 150;
    await userEvent.click(screen.getByRole('button', { name: 'Load more' }));
    await waitFor(() => {
      expect(app.queryClient.isFetching()).toBe(1);
    });
    mockReview.delayMs = 0;
    await act(() => invalidateReview(app.layer));
    await waitFor(() => {
      expect(within(list()).getAllByRole('listitem')).toHaveLength(100);
    });
  }, 15_000);

  it('counts arrivals in displayed group order and ignores new rows below the visible row @SHL-FR-56', async () => {
    const app = await openInbox('/inbox/review');
    await screen.findByRole('list', { name: 'Review proposals' });
    fireEvent.scroll(required(list().parentElement), { target: { scrollTop: 180 } });
    const proposal = required(seed(1)[0]);
    proposal.source_ref = 'TH-8';
    proposal.created_at = '2026-10-24T08:58:30Z';
    await act(() => invalidateReview(app.layer));
    await waitFor(() => {
      expect(link(proposal.key)).toBeInTheDocument();
    });
    expect(screen.queryByRole('button', { name: '1 new' })).toBeNull();
  });

  it('shows arrivals at the top without a pill or changing the selected proposal @SHL-FR-56', async () => {
    const app = await openInbox('/inbox/review?item=PC-1');
    await screen.findByRole('list', { name: 'Review proposals' });
    required(seed(1)[0]).created_at = '2026-10-24T12:00:00Z';
    await act(() => invalidateReview(app.layer));
    await waitFor(() => {
      expect(link('PC-20')).toBeInTheDocument();
    });
    expect(screen.queryByRole('button', { name: '1 new' })).toBeNull();
    expect(app.router.state.location.search.item).toBe('PC-1');
  });

  it.each([
    ['codex_cli', 'thread', 'Codex', 'codex'],
    ['claude_code', 'thread', 'Claude Code', 'claude'],
    ['claude_code', 'loop_run', 'Loop', 'loop'],
    ['other_agent', 'thread', 'Agent', 'fallback'],
  ] as const)(
    'labels agent provider %s and kind %s accessibly @SHL-FR-60',
    async (provider, kind, label, drawn) => {
      const proposal = required(mockReview.items.get('PC-1'));
      if (proposal.proposer.type !== 'agent') throw new Error('Expected an agent');
      proposal.proposer.agent.provider = provider;
      proposal.proposer.agent.kind = kind;
      await openInbox('/inbox/review');
      await screen.findByRole('list', { name: 'Review proposals' });
      expect(within(row('PC-1')).getByRole('img', { name: label })).toHaveAttribute(
        'data-agent',
        drawn,
      );
      expect(row('PC-1')).toHaveTextContent('AI-generated');
    },
  );

  it('shows errors instead of old rows after a failed refetch and recovers on Retry @SHL-FR-60', async () => {
    const app = await openInbox('/inbox/review');
    await screen.findByRole('list', { name: 'Review proposals' });
    inboxServer.use(
      http.get('/api/v1/review/proposals', () => HttpResponse.json({}, { status: 500 })),
    );
    await act(() => invalidateReview(app.layer));
    expect(await screen.findByText('Could not load review proposals')).toBeInTheDocument();
    expect(screen.queryByRole('list', { name: 'Review proposals' })).toBeNull();
    inboxServer.resetHandlers();
    await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await screen.findByRole('list', { name: 'Review proposals' });
  });

  it('moves row focus with j/k and arrows, opens with Enter, and ignores keys outside the list @SHL-FR-60', async () => {
    const app = await openInbox('/inbox/review');
    await screen.findByRole('list', { name: 'Review proposals' });
    link('PC-1').focus();
    await userEvent.keyboard('j');
    expect(link('PC-3')).toHaveFocus();
    await userEvent.keyboard('k{ArrowDown}{ArrowDown}{ArrowUp}{Enter}');
    await waitFor(() => {
      expect(app.router.state.location.search.item).toBe('PC-3');
    });
    expect(link('PC-3')).toHaveAttribute('aria-current', 'true');
    await userEvent.click(screen.getByRole('button', { name: 'Filters' }));
    const input = await screen.findByRole('textbox', { name: 'Kind' });
    await userEvent.type(input, 'jk');
    expect(input).toHaveValue('jk');
    expect(app.router.state.location.search.item).toBe('PC-3');
  });

  it.each(['key', 'id'] as const)(
    'virtualises above 200 rows and retains selection by %s and keyboard focus @SHL-FR-60',
    async (identifier) => {
      const items = seed(250);
      vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(400);
      vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(420);
      inboxServer.use(
        http.get('/api/v1/review/proposals', () => HttpResponse.json({ items, next_cursor: null })),
      );
      const selected = required(items.at(-1));
      await openInbox(`/inbox/review?item=${selected[identifier]}`);
      await screen.findByRole('list', { name: 'Review proposals' });
      expect(within(list()).getAllByRole('listitem').length).toBeLessThan(40);
      expect(link('PC-269')).toHaveAttribute('aria-current', 'true');
      link('PC-20').focus();
      await userEvent.keyboard('jj');
      expect(link('PC-22')).toHaveFocus();
      expect(link('PC-269')).toBeInTheDocument();
      expect(row('PC-269')).toHaveAttribute('aria-posinset', '250');
      expect(row('PC-269')).toHaveAttribute('aria-setsize', '250');
    },
  );

  it('shows stale, edited and non-pending state pills @SHL-FR-60', async () => {
    const proposal = required(mockReview.items.get('PC-4'));
    proposal.stale_at = '2026-10-24T09:00:00Z';
    required(proposal.decision).edited = true;
    await openInbox('/inbox/review?state=any');
    await screen.findByRole('list', { name: 'Review proposals' });
    expect(row('PC-4')).toHaveTextContent('Stale');
    expect(row('PC-4')).toHaveTextContent('Edited');
    expect(row('PC-4')).toHaveTextContent('Could not apply');
  });

  it('shows the default and filtered empty states and clears filters without closing detail @SHL-FR-60', async () => {
    mockReview.items.clear();
    const app = await openInbox('/inbox/review');
    expect(await screen.findByText('Nothing is waiting for your review')).toBeInTheDocument();
    await act(() =>
      app.router.navigate({ to: '.', search: { kind: 'tasks.edit', item: 'PC-999' } } as never),
    );
    expect(await screen.findByText('No proposals match these filters')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Clear filters' }));
    await waitFor(() => {
      expect(app.router.state.location.search).toEqual({ item: 'PC-999' });
    });
  });

  it('delays the initial loading state for 300 ms @SHL-FR-60', async () => {
    inboxServer.use(
      http.get('/api/v1/review/proposals', async () => {
        await delay(650);
        return HttpResponse.json({ items: [], next_cursor: null });
      }),
    );
    await openInbox('/inbox/review');
    expect(screen.queryByText('Loading review proposals…')).toBeNull();
    expect(await screen.findByText('Loading review proposals…')).toBeInTheDocument();
    expect(await screen.findByText('Nothing is waiting for your review')).toBeInTheDocument();
  });

  it.each(['PC-1', 'PC-999'])(
    'loads an independently fetched detail for %s @SHL-FR-60',
    async (key) => {
      await openInbox(`/inbox/review?item=${key}`);
      const detail = await screen.findByRole('region', { name: 'Proposal detail' });
      if (key === 'PC-1') {
        expect(
          await within(detail).findByRole('heading', { name: key, level: 2 }),
        ).toBeInTheDocument();
        expect(detail).toHaveTextContent('Pending');
        expect(within(detail).getAllByRole('link', { name: 'T-1' }).length).toBeGreaterThan(0);
      } else {
        expect(
          await within(detail).findByRole('heading', { name: 'Proposal not found' }),
        ).toBeInTheDocument();
      }
    },
  );

  it.each([
    [403, "You don't have access to this proposal"],
    [500, 'Could not load proposal'],
  ])(
    'renders the minimal detail HTTP %i state without stale content @SHL-FR-60',
    async (status, text) => {
      inboxServer.use(
        http.get('/api/v1/review/proposals/PC-1', () => HttpResponse.json({}, { status })),
      );
      await openInbox('/inbox/review?item=PC-1');
      const detail = await screen.findByRole('region', { name: 'Proposal detail' });
      expect(await within(detail).findByText(text)).toBeInTheDocument();
      expect(within(detail).queryByText('Pending')).toBeNull();
      if (status === 500) {
        inboxServer.resetHandlers();
        await userEvent.click(within(detail).getByRole('button', { name: 'Retry' }));
        expect(await within(detail).findByText('Pending')).toBeInTheDocument();
      }
    },
  );

  it('renders a delayed loading state in the minimal detail @SHL-FR-60', async () => {
    inboxServer.use(
      http.get('/api/v1/review/proposals/PC-1', async () => {
        await delay(650);
        return HttpResponse.json(required(mockReview.items.get('PC-1')));
      }),
    );
    await openInbox('/inbox/review?item=PC-1');
    const detail = await screen.findByRole('region', { name: 'Proposal detail' });
    expect(within(detail).queryByText('Loading proposal…')).toBeNull();
    expect(await within(detail).findByText('Loading proposal…')).toBeInTheDocument();
    expect(await within(detail).findByText('Pending')).toBeInTheDocument();
  });
});
