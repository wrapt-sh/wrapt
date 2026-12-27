import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockThreads, seedMockOnlyCodex } from '@/mocks/threads';
import { open, server, setupThreadsWorld } from './harness';

/*
 * The list filter (threads-composer D3, TC2): *Mine* and the agent include-list, in the URL
 * (ADR-0026), sent to the list and the counts as `owner=<my id>` and the repeatable `agent`.
 * The assertions read the requests MSW sees.
 */
setupThreadsWorld();

const MAYA = MOCK_USERS[0]?.user.id ?? '';

let requests: URL[] = [];
const onRequest = ({ request }: { request: Request }): void => {
  requests.push(new URL(request.url));
};
beforeEach(() => {
  requests = [];
  server.events.on('request:start', onRequest);
});
afterEach(() => {
  server.events.removeListener('request:start', onRequest);
});

const lists = () => requests.filter((u) => u.pathname === '/api/v1/threads');
const countsReads = () => requests.filter((u) => u.pathname === '/api/v1/threads/counts');
const lastList = (group: 'open' | 'finished' = 'open') =>
  lists()
    .filter((u) => u.searchParams.get('group') === group)
    .at(-1);

const list = () => screen.findByRole('navigation', { name: 'Threads' });
const filterButton = async () =>
  within(await list()).findByRole('button', { name: /^Filter threads/ });
async function openFilter(user: ReturnType<typeof userEvent.setup>): Promise<HTMLElement> {
  await user.click(await filterButton());
  return screen.findByRole('dialog', { name: 'Filter threads' });
}
const agentRow = (pop: HTMLElement, label: string): HTMLElement => {
  const button = within(pop).getByRole('button', { name: new RegExp(`^${label}`) });
  const row = button.parentElement;
  if (!row) throw new Error('no agent row');
  return row;
};
const ownedBy = (id: string) =>
  [...mockThreads.threads.values()].filter((rec) => rec.thread.owner_id === id).length;
const byAgent = (agent: string) =>
  [...mockThreads.threads.values()].filter((rec) => rec.thread.agent === agent).length;

describe('the filter popover', () => {
  it('lists the agents in their fixed order, whatever the options put first (OS5b-1)', async () => {
    // The options list usable agents first; the filter is about existing threads, so it keeps
    // Claude Code, Codex, OpenCode.
    seedMockOnlyCodex();
    const user = userEvent.setup();
    await open('/threads/TH-1');
    const pop = await openFilter(user);
    const names = within(pop)
      .getAllByRole('button', { name: /^(Claude Code|Codex|OpenCode)/ })
      .map(
        (b) =>
          /^(Claude Code|Codex|OpenCode)/.exec(b.getAttribute('aria-label') ?? b.textContent)?.[1],
      );
    expect(names).toEqual(['Claude Code', 'Codex', 'OpenCode']);
  });

  it('shows the counts: all, mine and one per agent', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    const pop = await openFilter(user);
    const all = [...mockThreads.threads.values()].length;
    await waitFor(() => {
      expect(within(pop).getByRole('button', { name: /^All threads/ })).toHaveTextContent(
        String(all),
      );
    });
    expect(within(pop).getByRole('button', { name: /^My threads/ })).toHaveTextContent(
      String(ownedBy(MAYA)),
    );
    expect(
      within(agentRow(pop, 'Claude Code')).getByRole('button', { name: /^Claude Code/ }),
    ).toHaveTextContent(String(byAgent('claude')));
    expect(agentRow(pop, 'Codex')).toHaveTextContent(String(byAgent('codex')));
    // Every agent is ticked and All threads is chosen: no filter, no footer.
    expect(within(pop).getByRole('button', { name: /^All threads/ })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(within(pop).getByRole('button', { name: /^Codex/ })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(within(pop).queryByRole('button', { name: 'Show all threads' })).toBeNull();
    expect(await filterButton()).toHaveAccessibleName('Filter threads');
  });

  it('My threads sets owner=me and sends the owner id', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads/TH-1');
    const pop = await openFilter(user);
    await user.click(within(pop).getByRole('button', { name: /^My threads/ }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ owner: 'me' });
    });
    await waitFor(() => {
      expect(lastList()?.searchParams.get('owner')).toBe(MAYA);
    });
    expect(lastList('open')?.searchParams.getAll('agent')).toEqual([]);
    // The agent counts follow the owner.
    await waitFor(() => {
      expect(countsReads().some((u) => u.searchParams.get('owner') === MAYA)).toBe(true);
    });
    // The button shows the dot and names the filter; the group label says it too.
    const button = await filterButton();
    expect(button).toHaveAccessibleName('Filter threads: Mine');
    expect(button.querySelector('[data-slot="filter-dot"]')).not.toBeNull();
    const group = await within(await list()).findByRole('group', { name: 'Threads' });
    expect(within(group).getByText(/Mine/)).toBeVisible();
    // Only Maya's threads are listed.
    await waitFor(() => {
      for (const link of within(group).getAllByRole('link')) {
        const rec = mockThreads.threads.get(
          (link.getAttribute('href') ?? '').split('?')[0]?.split('/')[2] ?? '',
        );
        expect(rec?.thread.owner_id).toBe(MAYA);
      }
    });
  });

  it('unticking Codex and OpenCode sends agent=claude', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads/TH-1');
    const pop = await openFilter(user);
    await user.click(within(pop).getByRole('button', { name: /^Codex/ }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ agent: ['claude', 'opencode'] });
    });
    await user.click(within(pop).getByRole('button', { name: /^OpenCode/ }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ agent: ['claude'] });
    });
    await waitFor(() => {
      expect(lastList()?.searchParams.getAll('agent')).toEqual(['claude']);
    });
    expect(within(pop).getByRole('button', { name: /^Codex/ })).toHaveAttribute(
      'aria-pressed',
      'false',
    );
    expect(await filterButton()).toHaveAccessibleName('Filter threads: Claude Code');
    const group = await within(await list()).findByRole('group', { name: 'Threads' });
    await waitFor(() => {
      expect(within(group).queryByRole('link', { name: /Interim read/ })).toBeNull();
    });
    // Ticking them again is the same as no filter.
    await user.click(within(pop).getByRole('button', { name: /^Codex/ }));
    await user.click(within(pop).getByRole('button', { name: /^OpenCode/ }));
    await waitFor(() => {
      expect(router.state.location.search).not.toHaveProperty('agent');
    });
  });

  it('keeps the last ticked agent, since an empty list would mean every agent', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads/TH-1?agent=claude');
    const pop = await openFilter(user);
    await user.click(within(pop).getByRole('button', { name: /^Claude Code/ }));
    expect(router.state.location.search).toMatchObject({ agent: ['claude'] });
  });

  it('Only sends one agent', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads/TH-1');
    const pop = await openFilter(user);
    await user.click(within(agentRow(pop, 'Codex')).getByRole('button', { name: 'Only' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ agent: ['codex'] });
    });
    await waitFor(() => {
      expect(lastList()?.searchParams.getAll('agent')).toEqual(['codex']);
    });
  });

  it('Show all threads clears both and sends neither', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads/TH-1?owner=me&agent=claude');
    const pop = await openFilter(user);
    await user.click(within(pop).getByRole('button', { name: 'Show all threads' }));
    await waitFor(() => {
      expect(router.state.location.search).not.toHaveProperty('owner');
      expect(router.state.location.search).not.toHaveProperty('agent');
    });
    const before = lists().length;
    await waitFor(() => {
      const last = lists().at(-1);
      expect(lists().length).toBeGreaterThan(before - 1);
      expect(last?.searchParams.has('owner')).toBe(false);
      expect(last?.searchParams.has('agent')).toBe(false);
    });
    expect(screen.queryByRole('button', { name: 'Show all threads' })).toBeNull();
  });
});

describe('the filter in the URL (ADR-0026)', () => {
  it('sends a filter from the URL on the first read', async () => {
    await open('/threads/TH-1?owner=me&agent=claude');
    await list();
    await waitFor(() => {
      const read = lastList();
      expect(read?.searchParams.get('owner')).toBe(MAYA);
      expect(read?.searchParams.getAll('agent')).toEqual(['claude']);
    });
    // The Done count reads the counts with the same filter.
    await waitFor(() => {
      expect(
        countsReads().some(
          (u) => u.searchParams.get('owner') === MAYA && u.searchParams.get('agent') === 'claude',
        ),
      ).toBe(true);
    });
  });

  it('round-trips: the URL the filter wrote opens the same filter after a reload', async () => {
    const user = userEvent.setup();
    const first = await open('/threads/TH-1');
    const pop = await openFilter(user);
    await user.click(within(pop).getByRole('button', { name: /^My threads/ }));
    await user.click(within(pop).getByRole('button', { name: /^Codex/ }));
    await user.click(within(pop).getByRole('button', { name: /^OpenCode/ }));
    await waitFor(() => {
      expect(first.router.state.location.search).toMatchObject({
        owner: 'me',
        agent: ['claude'],
      });
    });
    const href = first.router.state.location.href;
    first.unmount();
    await open(href);
    expect(await filterButton()).toHaveAccessibleName('Filter threads: Mine · Claude Code');
    const group = await within(await list()).findByRole('group', { name: 'Threads' });
    await waitFor(() => {
      const links = within(group).getAllByRole('link');
      expect(links.length).toBeGreaterThan(0);
      for (const link of links) {
        const rec = mockThreads.threads.get(
          link.getAttribute('href')?.split('?')[0]?.split('/')[2] ?? '',
        );
        expect(rec?.thread.owner_id).toBe(MAYA);
        expect(rec?.thread.agent).toBe('claude');
      }
    });
  });

  it('survives moving between threads and to /threads', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads/TH-1?owner=me&agent=claude&info=1');
    const group = await within(await list()).findByRole('group', { name: 'Threads' });
    const other = within(group)
      .getAllByRole('link')
      .find((link) => !link.getAttribute('href')?.startsWith('/threads/TH-1'));
    if (!other) throw new Error('no second row');
    await user.click(other);
    await waitFor(() => {
      expect(router.state.location.pathname).not.toBe('/threads/TH-1');
    });
    expect(router.state.location.search).toMatchObject({
      owner: 'me',
      agent: ['claude'],
      info: 1,
    });
    await user.click(await screen.findByRole('button', { name: 'New thread' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/threads');
    });
    // The list filter travels to the composer's screen; `new` is the phone's step, not this one.
    expect(router.state.location.search).toMatchObject({ owner: 'me' });
    expect(router.state.location.search).not.toHaveProperty('new');
  });

  it('says no open threads match, and Show all clears the filter', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads/TH-1?owner=me&agent=codex');
    const note = await screen.findByText('No open threads match.');
    expect(note).toBeVisible();
    await user.click(within(note.parentElement ?? note).getByRole('button', { name: 'Show all' }));
    await waitFor(() => {
      expect(router.state.location.search).not.toHaveProperty('owner');
      expect(router.state.location.search).not.toHaveProperty('agent');
    });
    expect(screen.queryByText('No open threads match.')).toBeNull();
  });

  it('leaves the shell counts unfiltered', async () => {
    await open('/threads/TH-1?owner=me&agent=claude');
    await list();
    // The shell's own counts read (tab counts, Home) carries no filter.
    await waitFor(() => {
      expect(
        countsReads().some((u) => !u.searchParams.has('owner') && !u.searchParams.has('agent')),
      ).toBe(true);
    });
  });
});
