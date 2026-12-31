import { setModuleApi } from '@/data/module-api';
import { resetMockTasks } from '@/mocks/tasks';
import { resetMockThreads } from '@/mocks/threads';
import type { InboxItem } from '@/shell/inbox/api';
import type {
  LaunchModeSpec,
  ModuleManifest,
  Suggestion,
  SuggestionSourceProps,
} from '@/shell/sdk/manifest';
import { onlineManager } from '@tanstack/react-query';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { delay, http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { useEffect } from 'react';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { getDataLayer, setDataLayer } from '@/data/current';
import { handlers } from '@/mocks/handlers';
import { mockInbox, raiseMockItem, resetMockInbox } from '@/mocks/inbox';
import { MOCK_USERS } from '@/mocks/fixtures';
import { resetMockState } from '@/mocks/state';
import { mockBootstrap } from '@/shell/mocks/user';
import { initProjects, resetProjects } from '@/shell/projects/store';
import { signInMock } from '@/shell/states/test-harness';
import { fixtureModules } from '@/test/fixtures/modules';
import { createFixtureServices } from '@/test/fixtures/services';
import { findWord, openList } from '@/test/home/words';
import { renderApp } from '@/test/render-app';

/*
 * Needs you on Home (PRD-00 SHL-FR-144; mockup `lpNeeds`, `lpNeedRow`; Home Focus plan D4): the
 * person's open items in Needs action order, one line each, opened from the Needs you word. Five
 * rows and any later item with a suggestion; then Show N more and the Inbox link.
 */

function required<T>(value: T | undefined | null): T {
  if (value == null) throw new Error('Missing Needs you fixture');
  return value;
}

const server = setupServer(...handlers);
const userId = required(MOCK_USERS[0]).user.id;
const requests: string[] = [];
let signed: ReturnType<typeof signInMock>;

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
  server.events.on('request:start', ({ request }) => requests.push(request.url));
});
afterAll(() => {
  server.close();
});
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date('2026-10-20T09:30:00Z'));
  localStorage.clear();
  sessionStorage.clear();
  resetMockState();
  resetMockInbox();
  required(mockInbox.items.get(userId)).clear();
  signed = signInMock();
  resetMockTasks();
  resetMockThreads();
  setModuleApi(signed.api);
  requests.length = 0;
});
afterEach(() => {
  getDataLayer().dispose();
  getDataLayer().queryClient.clear();
  setDataLayer(undefined);
  setModuleApi(undefined);
  server.resetHandlers();
  onlineManager.setOnline(true);
  vi.useRealTimers();
  vi.restoreAllMocks();
});

function seed(partial: Partial<InboxItem> & { project_id?: string | null } = {}) {
  return raiseMockItem(userId, { class: 'action_item', ...partial });
}
function openHome(
  options: { modules?: readonly ModuleManifest[]; role?: 'admin' | 'member' } = {},
  url = '/',
) {
  return renderApp(url, { services: createFixtureServices({ api: signed.api, ...options }) });
}
const fixtureMode = (id: string): LaunchModeSpec => ({
  id,
  label: `Mode ${id}`,
  priority: 2,
  inputLabel: `Describe ${id}`,
  placeholder: `Placeholder of ${id}`,
  useAvailability: () => ({ available: true }),
  Controls: () => null,
});
/** The fixture modules with a box (mode `one`) and Tasks suggesting `items`. */
function withSuggestions(items: readonly Suggestion[]): ModuleManifest[] {
  return fixtureModules.map((module) => {
    if (module.id === 'threads') return { ...module, launch: [fixtureMode('one')] };
    if (module.id === 'tasks')
      return {
        ...module,
        homeSuggestions: function TaskSuggestions({ report }: SuggestionSourceProps) {
          useEffect(() => {
            report(items);
          }, [report]);
          return null;
        },
      };
    return module;
  });
}
const suggestion = (ref: string, overrides: Partial<Suggestion> = {}): Suggestion => ({
  id: ref,
  module: 'tasks',
  ref,
  reason: 'due today',
  title: `Start a thread on ${ref}`,
  short: `Start on ${ref}`,
  verb: 'Start a thread',
  rank: 0,
  prefill: { mode: 'one', text: `Work on [[${ref}]].`, pills: [{ ref, title: `Title of ${ref}` }] },
  ...overrides,
});
const titles = (list: HTMLElement) =>
  [...list.querySelectorAll('.lp-it-t')].map((t) => t.textContent);

describe('Home: Needs you (SHL-FR-144)', () => {
  it('N1 shows five rows and a later one with a suggestion, then Show N more, Show fewer and the Inbox link', async () => {
    for (let i = 0; i < 8; i++)
      seed({
        title: `Action ${String(i)}`,
        severity: 'warn',
        subject_ref: `T-${String(1 + i)}`,
        created_at: new Date(Date.UTC(2026, 9, 19, 12) - i * 1000).toISOString(),
      });
    await openHome({ modules: withSuggestions([suggestion('T-7')]) });
    const list = await openList('Needs you');
    await within(list).findByText('Action 0');
    await waitFor(() => {
      expect(titles(list)).toEqual([
        'Action 0',
        'Action 1',
        'Action 2',
        'Action 3',
        'Action 4',
        'Action 6',
      ]);
    });
    await userEvent.click(within(list).getByRole('button', { name: 'Show 2 more' }));
    expect(titles(list)).toHaveLength(8);
    await userEvent.click(within(list).getByRole('button', { name: 'Show fewer' }));
    expect(titles(list)).toHaveLength(6);
    const inbox = within(list).getByRole('link', { name: /^Inbox/ });
    expect(inbox).toHaveAttribute('href', '/inbox/needs_action');
    expect(inbox).toHaveTextContent('Inbox8');
  });

  it('N1 the list toggle resets Show more', async () => {
    for (let i = 0; i < 7; i++) seed({ title: `Action ${String(i)}` });
    await openHome();
    let list = await openList('Needs you');
    await userEvent.click(await within(list).findByRole('button', { name: 'Show 2 more' }));
    await userEvent.click(await findWord('Needs you'));
    list = await openList('Needs you');
    expect(await within(list).findByRole('button', { name: 'Show 2 more' })).toBeVisible();
  });

  it('N1 draws one line per item: the severity dot, the title, where it comes from and the action', async () => {
    seed({
      title: 'Payment failed',
      severity: 'bad',
      primary_action: 'reply',
      subject_ref: 'T-205',
    });
    await openHome();
    const list = await openList('Needs you');
    const row = required(
      (await within(list).findByText('Payment failed')).closest<HTMLElement>('.lp-it'),
    );
    expect(row.querySelector('.sev.bad')).not.toBeNull();
    expect(within(row).getByText('Urgent.', { exact: false })).toHaveClass('sr-only');
    expect(within(row).getByText('Reply')).toHaveClass('lp-it-v');
    expect(row.querySelector('.lp-it-s time')).not.toBeNull();
  });

  it.each(['open', 'custom'] as const)(
    'N2 opens the subject in the peek for %s and marks the item seen',
    async (primary_action) => {
      seed({ title: 'Check this sample', primary_action });
      const { router } = await openHome();
      const list = await openList('Needs you');
      await userEvent.click(await within(list).findByRole('button', { name: /Check this sample/ }));
      await waitFor(() => {
        expect(router.state.location.search).toMatchObject({ peek: 'T-1' });
      });
      await waitFor(() => {
        expect(
          mockInbox.requests.some(
            (r) => r.method === 'POST' && (r.body as { action?: string }).action === 'seen',
          ),
        ).toBe(true);
      });
    },
  );

  it.each([
    ['reply', '/tasks/T-205', 'comments'],
    ['review', '/inbox/review', ''],
  ] as const)('N2 opens the target of the %s action', async (primary_action, pathname, hash) => {
    seed({ title: 'Follow up', subject_ref: 'T-205', primary_action });
    const { router } = await openHome();
    const list = await openList('Needs you');
    await userEvent.click(await within(list).findByRole('button', { name: /Follow up/ }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe(pathname);
    });
    expect(router.state.location.hash).toBe(hash);
  });

  it('N2 opens the seeded review request at PC-1', async () => {
    resetMockInbox();
    const item = required(
      [...required(mockInbox.items.get(userId)).values()].find(
        (item) => item.type_id === 'review.request' && item.source_ref === 'PC-1',
      ),
    );
    const { router } = await openHome();
    const list = await openList('Needs you');
    await userEvent.click(
      await within(list).findByRole('button', {
        name: new RegExp(item.title.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')),
      }),
    );
    await waitFor(() => {
      expect(router.state.location.href).toBe('/inbox/review?item=PC-1');
    });
  });

  it('N2 opens a reconnect item at its connection screen, never the peek', async () => {
    seed({
      title: 'Granola needs to be reconnected',
      type_id: 'harness.connection_reauth',
      subject_ref: 'integrations:connection:0192f3a0-0000-7000-8000-0000000c0002',
      primary_action: 'open',
    });
    const { router } = await openHome({ role: 'admin' });
    const list = await openList('Needs you');
    const row = await within(list).findByRole('button', { name: /Granola needs/ });
    // The tooltip names where it leads, never the raw connection id.
    expect(row).toHaveAttribute('title', 'Granola needs to be reconnected · Admin → Integrations');
    await userEvent.click(row);
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/admin/integrations');
    });
    expect(router.state.location.search).not.toHaveProperty('peek');
  });

  it('N3 opens an action item at its subject, with Create task beside it', async () => {
    seed({ title: 'Send the deck', primary_action: 'create_task', subject_ref: 'T-205' });
    const { router } = await openHome();
    const list = await openList('Needs you');
    const row = required(
      (await within(list).findByText('Send the deck')).closest<HTMLElement>('.lp-it'),
    );
    const create = within(row).getByRole('button', { name: 'Create task' });
    expect(create.closest('.lp-it-a')).not.toBeNull();
    await userEvent.click(within(row).getByRole('button', { name: /Send the deck/ }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ peek: 'T-205' });
    });
  });

  it('N4 shows the suggestion about an item as its action: the verb fills the box and closes the list', async () => {
    seed({ title: 'Pricing page is due', subject_ref: 'T-9' });
    await openHome({ modules: withSuggestions([suggestion('T-9')]) });
    const list = await openList('Needs you');
    const row = required(
      (await within(list).findByText('Pricing page is due')).closest<HTMLElement>('.lp-it'),
    );
    const verb = await within(row).findByRole('button', { name: 'Start a thread' });
    expect(verb).toHaveAttribute('title', 'Start a thread on T-9. Fills the box; you send it.');
    expect(within(row).queryByText('Open', { selector: '.lp-it-v' })).toBeNull();
    await userEvent.click(verb);
    const box = screen.getByRole('textbox', { name: 'Describe one' });
    await waitFor(() => {
      expect(box).toHaveFocus();
    });
    expect(box).toHaveValue('Work on [[T-9]].');
    expect(screen.queryByRole('region', { name: 'Needs you' })).toBeNull();
    expect((await findWord('Needs you')).getAttribute('aria-expanded')).toBe('false');
  });

  it('N4 hides the suggestion with its ×, until tomorrow, and keeps the focus on the row', async () => {
    seed({ title: 'Pricing page is due', subject_ref: 'T-9' });
    await openHome({ modules: withSuggestions([suggestion('T-9')]) });
    const list = await openList('Needs you');
    const row = required(
      (await within(list).findByText('Pricing page is due')).closest<HTMLElement>('.lp-it'),
    );
    await userEvent.click(
      await within(row).findByRole('button', { name: 'Hide this suggestion until tomorrow' }),
    );
    await waitFor(() => {
      expect(within(row).queryByRole('button', { name: 'Start a thread' })).toBeNull();
    });
    expect(within(row).getByText('Reply')).toHaveClass('lp-it-v');
    await waitFor(() => {
      expect(within(row).getByRole('button', { name: /Pricing page is due/ })).toHaveFocus();
    });
    expect(
      (JSON.parse(localStorage.getItem('wrapt.home.dismissed') ?? '{}') as { items?: unknown[] })
        .items,
    ).toHaveLength(1);
    // The chip is gone too: one list of suggestions.
    await userEvent.click(await findWord('Needs you'));
    expect(screen.queryByRole('button', { name: /^Start on T-9/ })).toBeNull();
  });

  it("N5 shows the project chip on another project's item only", async () => {
    const project = (n: string, slug: string, name: string) => ({
      id: `019a0000-0000-7000-8000-00000000000${n}`,
      slug,
      name,
      role: 'member' as const,
      modules: [],
    });
    initProjects({
      ...mockBootstrap,
      isolation: true,
      projects: [project('1', 'default', 'Acme'), project('2', 'halcyon', 'Halcyon')],
    });
    try {
      seed({ title: 'Halcyon pricing', project_id: '019a0000-0000-7000-8000-000000000002' });
      seed({ title: 'Acme follow-up', project_id: '019a0000-0000-7000-8000-000000000001' });
      await openHome({}, '/default');
      const list = await openList('Needs you');
      const other = await within(list).findByRole('button', { name: /Halcyon pricing/ });
      expect(within(other).getByText('Halcyon')).toHaveClass('prj-chip');
      const own = within(list).getByRole('button', { name: /Acme follow-up/ });
      expect(within(own).queryByText('Acme')).toBeNull();
    } finally {
      resetProjects();
    }
  });

  it('N6 reads the first 50 items of Needs action', async () => {
    seed({ title: 'One' });
    await openHome();
    await openList('Needs you');
    await waitFor(() => {
      expect(
        requests
          .map((url) => new URL(url))
          .filter((url) => url.pathname === '/api/v1/inbox/items')
          .map((url) => Object.fromEntries(url.searchParams)),
      ).toEqual([{ tab: 'needs_action', limit: '50' }]);
    });
  });

  it('says "Nothing needs you." when empty', async () => {
    await openHome();
    const list = await openList('Needs you');
    expect(await within(list).findByText('Nothing needs you.')).toBeVisible();
    expect(within(list).queryByRole('listitem')).toBeNull();
  });

  it('shows a quiet loading state while it loads', async () => {
    server.use(
      http.get('/api/v1/inbox/items', async () => {
        await delay(700);
        return HttpResponse.json({ items: [], next_cursor: null });
      }),
    );
    await openHome();
    const list = await openList('Needs you');
    expect(await within(list).findByRole('status')).toHaveTextContent(/Loading/);
    expect(await within(list).findByText('Nothing needs you.')).toBeVisible();
  });
});
