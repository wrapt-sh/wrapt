import { setModuleApi } from '@/data/module-api';
import { registry as appRegistry } from '@/shell/modules';
import { resetMockTasks } from '@/mocks/tasks';
import { resetMockThreads } from '@/mocks/threads';
import type { InboxItem } from '@/shell/inbox/api';
import type {
  LaunchModeSpec,
  LiveRow,
  LiveSourceProps,
  ModuleManifest,
  SuggestionSourceProps,
} from '@/shell/sdk/manifest';
import { onlineManager } from '@tanstack/react-query';
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { useEffect, useSyncExternalStore } from 'react';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { getDataLayer, setDataLayer } from '@/data/current';
import { handlers } from '@/mocks/handlers';
import { mockInbox, raiseMockItem, resetMockInbox } from '@/mocks/inbox';
import { MOCK_USERS } from '@/mocks/fixtures';
import { resetMockState } from '@/mocks/state';
import { invalidateInbox } from '@/shell/inbox/api';
import { mockBootstrap } from '@/shell/mocks/user';
import { usePaletteStore } from '@/shell/palette/store';
import { initProjects, resetProjects } from '@/shell/projects/store';
import { signInMock } from '@/shell/states/test-harness';
import { runAxe } from '@/test/axe';
import { createFixtureModules, fixtureModules } from '@/test/fixtures/modules';
import { createFixtureServices } from '@/test/fixtures/services';
import { findWord, openList, queryWord } from '@/test/home/words';
import { renderApp } from '@/test/render-app';

/*
 * Home as Focus (HF1;
 * PRD-00 SHL-FR-140, -141; mockup `vHome`): the greeting, the box, the suggestions under it and the
 * row of words at the bottom, each opening its list. Needs you's rows have their own tests in
 * `needs-you.test.tsx`; the suggestions, Jump back in, Live now, Finish setting up and Ask theirs.
 */

function required<T>(value: T | undefined | null): T {
  if (value == null) throw new Error('Missing Home fixture');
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
  vi.setSystemTime(new Date('2026-10-20T00:30:00Z'));
  localStorage.clear();
  sessionStorage.clear();
  resetMockState();
  resetMockInbox();
  required(mockInbox.items.get(userId)).clear();
  signed = signInMock();
  resetMockTasks();
  resetMockThreads();
  setModuleApi(signed.api);
  usePaletteStore.setState({ open: false, invoker: null });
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
interface HomeOptions {
  timeZone?: string | null;
  identityZone?: string;
  modules?: readonly ModuleManifest[];
  role?: 'admin' | 'member' | 'guest';
  features?: readonly string[];
}
function openHomeAt(url: string, options: HomeOptions = {}) {
  const services = createFixtureServices({ api: signed.api, ...options });
  services.bootstrap = {
    ...services.bootstrap,
    user: { ...services.bootstrap.user, timezone: options.identityZone ?? 'UTC' },
    preferences: { ...services.bootstrap.preferences, time_zone: options.timeZone ?? null },
  };
  return renderApp(url, { services });
}
function openHome(options: HomeOptions = {}) {
  return openHomeAt('/', options);
}

/** A launch mode of a fixture module: its box placeholder names it, its chips say so. */
function fixtureMode(id: string, overrides: Partial<LaunchModeSpec> = {}): LaunchModeSpec {
  return {
    id,
    label: `Mode ${id}`,
    priority: 2,
    inputLabel: `Describe ${id}`,
    placeholder: `Placeholder of ${id}`,
    useAvailability: () => ({ available: true }),
    Controls: () => <p>Chips of {id}</p>,
    ...overrides,
  };
}
/** The fixture modules with `patch` applied to the module `id`. */
function withModule(
  id: string,
  patch: Partial<ModuleManifest>,
  base: readonly ModuleManifest[] = fixtureModules,
) {
  return base.map((module) => (module.id === id ? { ...module, ...patch } : module));
}
/** A headless Live now source that reports `rows`, and `running` when given. */
function liveSource(rows: readonly LiveRow[], running?: number) {
  return function FixtureLive({ report }: LiveSourceProps) {
    useEffect(() => {
      report(rows, running);
    }, [report]);
    return null;
  };
}
const liveRow = (module: string, id: string, overrides: Partial<LiveRow> = {}): LiveRow => ({
  id,
  module,
  text: `Row ${id}`,
  tone: 'good',
  rank: 0,
  ...overrides,
});
/** Fixture modules with a box (mode `one` on Threads). */
const withBox = (base: readonly ModuleManifest[] = fixtureModules) =>
  withModule('threads', { launch: [fixtureMode('one')] }, base);

const page = (container: HTMLElement) =>
  required(container.querySelector<HTMLElement>('[data-home-page]'));
const column = (container: HTMLElement) => required(page(container).querySelector('.lp'));
const wordLabels = () =>
  [...document.querySelectorAll<HTMLElement>('.lp-word')].map((w) =>
    w.textContent.replace(/\s+/g, ' ').trim(),
  );

describe('Home: the Focus page (SHL-FR-140)', () => {
  it('puts the subtitle after the title and the search hint at the end of the view bar, without ⌘J while Ask is unavailable', async () => {
    await openHome();
    const subtitle = screen.getByText('Ask, start work, or pick up where you left off');
    expect(subtitle.closest('[data-view-bar="tabs"]')).toBeInTheDocument();
    const end = required(document.querySelector<HTMLElement>('[data-view-bar="end"]'));
    expect(end).toHaveTextContent(/(⌘K|Ctrl K)\s*search/);
    expect(end).not.toHaveTextContent(/ask from anywhere/);
  });

  it('is the mockup tree: a column with the greeting, the box, then the row of words at the bottom', async () => {
    const { container } = await openHome({ modules: withBox() });
    const outer = page(container);
    expect(outer).toHaveClass('lp-outer');
    expect(outer.parentElement?.tagName).toBe('MAIN');
    const lp = column(container);
    const greeting = within(outer).getByRole('heading', { level: 2 });
    expect(greeting.parentElement).toHaveClass('lp-hello');
    const box = await screen.findByRole('region', { name: 'Mode one' });
    expect(box).toHaveClass('panel', 'lp-box');
    const low = required(lp.querySelector<HTMLElement>('.lp-low'));
    expect(within(low).getByRole('button', { name: /^Needs you/ })).toHaveClass('lp-word');
    expect(greeting.compareDocumentPosition(box) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(box.compareDocumentPosition(low) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(lp).not.toHaveClass('nobox');
  });

  it('H1 shows the greeting alone above the box: no summary and no module count', async () => {
    seed({ title: 'Something to do' });
    const { container } = await openHome({ modules: withBox() });
    await screen.findByRole('region', { name: 'Mode one' });
    expect(container.querySelector('[data-home-summary]')).toBeNull();
    expect(screen.queryByText(/thing needs you\.|things need you\./)).toBeNull();
    expect(appRegistry.modules.some((m) => Object.hasOwn(m, 'homeCount'))).toBe(false);
    expect(appRegistry.modules.some((m) => Object.hasOwn(m, 'home'))).toBe(false);
  });

  it('makes no company activity request (D1)', async () => {
    await openHome();
    await findWord('Needs you');
    expect(requests.filter((url) => new URL(url).pathname.includes('/activity'))).toEqual([]);
  });
});

describe('Home: the greeting (SHL-FR-140, plan E11)', () => {
  it.each([
    ['America/Los_Angeles', 'UTC', 'Good afternoon, Maya'],
    [null, 'Asia/Tokyo', 'Good morning, Maya'],
    ['UTC', 'Asia/Tokyo', 'Good evening, Maya'],
  ])(
    'greets by the hour in the profile time zone, with the identity zone as fallback (%s, %s)',
    async (timeZone, identityZone, greeting) => {
      await openHome({ timeZone, identityZone });
      expect(await screen.findByRole('heading', { level: 2, name: greeting })).toBeVisible();
    },
  );

  it.each([
    ['2026-10-20T04:59:00Z', 'Good evening, Maya'],
    ['2026-10-20T05:00:00Z', 'Good morning, Maya'],
    ['2026-10-20T11:59:00Z', 'Good morning, Maya'],
    ['2026-10-20T12:00:00Z', 'Good afternoon, Maya'],
    ['2026-10-20T17:59:00Z', 'Good afternoon, Maya'],
    ['2026-10-20T18:00:00Z', 'Good evening, Maya'],
  ])('at %s it says "%s" (05–12 morning, 12–18 afternoon)', async (at, greeting) => {
    vi.setSystemTime(new Date(at));
    await openHome({ timeZone: 'UTC' });
    expect(await screen.findByRole('heading', { level: 2, name: greeting })).toBeVisible();
  });
});

describe('Home: the row of words (SHL-FR-140, plan D3)', () => {
  it('H2 shows the words in order with their counts, Needs you with the Inbox count', async () => {
    // More open items than one page of Needs you reads: the word says the Inbox's count.
    for (let i = 0; i < 7; i++) seed({ title: `Action ${String(i)}`, severity: 'warn' });
    server.use(
      http.get('/api/v1/inbox/counts', () =>
        HttpResponse.json({
          all: 70,
          needs_action: 70,
          mentions: 0,
          review: 0,
          done: 0,
          snoozed: 0,
          unread: 3,
        }),
      ),
    );
    const modules = withModule('loops', {
      homeLive: liveSource([liveRow('loops', 'L-1'), liveRow('loops', 'L-2')], 3),
    });
    await openHome({ modules, role: 'admin' });
    await waitFor(() => {
      expect(wordLabels()).toEqual([
        'Needs you 70',
        expect.stringMatching(/^Jump back in \d+$/),
        'Live now 3',
        // The steps done of those done and to do (mockup `homeSetup`).
        expect.stringMatching(/^Finish setting up \d+ of \d+$/),
      ]);
    });
    // No red dot without a bad item; the green one while something runs.
    expect((await findWord('Needs you')).querySelector('.lp-dot')).toBeNull();
    expect((await findWord('Live now')).querySelector('.lp-dot.good')).not.toBeNull();
  });

  it('puts a red dot on Needs you for a bad item, and none on Live now while nothing runs', async () => {
    seed({ title: 'Payment failed', severity: 'bad' });
    await openHome();
    await waitFor(async () => {
      expect((await findWord('Needs you')).querySelector('.lp-dot.bad')).not.toBeNull();
    });
    await waitFor(() => {
      expect(wordLabels()).toContain('Live now 0');
    });
    expect((await findWord('Live now')).querySelector('.lp-dot')).toBeNull();
  });

  it('has no Finish setting up for a member, nor for an administrator with nothing to do', async () => {
    await openHome({ role: 'member' });
    await findWord('Needs you');
    expect(queryWord('Finish setting up')).toBeNull();
    expect(
      requests.filter((url) => new URL(url).pathname.startsWith('/api/v1/admin/instance')),
    ).toEqual([]);
  });

  it('H3 opens a list above the row, swaps it for another word, and closes it with the same word', async () => {
    seed({ title: 'Review the copy' });
    const { container } = await openHome({ modules: withBox() });
    const needs = await findWord('Needs you');
    expect(needs).toHaveAttribute('aria-expanded', 'false');
    expect(needs).toHaveAttribute('aria-controls', 'lp-fold');
    await userEvent.click(needs);
    const list = await screen.findByRole('region', { name: 'Needs you' });
    expect(list).toHaveClass('panel', 'lp-fold');
    expect(list.id).toBe('lp-fold');
    expect(needs).toHaveAttribute('aria-expanded', 'true');
    const words = required(container.querySelector('.lp-words'));
    expect(list.compareDocumentPosition(words) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(await within(list).findByText('Review the copy')).toBeVisible();

    await userEvent.click(await findWord('Live now'));
    expect(await screen.findByRole('region', { name: 'Live now' })).toBeVisible();
    expect(screen.queryByRole('region', { name: 'Needs you' })).toBeNull();
    expect(needs).toHaveAttribute('aria-expanded', 'false');

    const live = await findWord('Live now');
    await userEvent.click(live);
    expect(screen.queryByRole('region', { name: 'Live now' })).toBeNull();
    await waitFor(() => {
      expect(live).toHaveFocus();
    });
  });

  it('H3 hides the suggestions while a list is open', async () => {
    const suggestion = {
      id: 'T-9',
      module: 'tasks',
      ref: 'T-9',
      reason: 'due today',
      title: 'Start a thread on the pricing page',
      short: 'Start on T-9',
      verb: 'Start a thread',
      rank: 0,
      prefill: { mode: 'one', text: '', pills: [{ ref: 'T-9', title: 'Pricing page' }] },
    };
    const modules = withModule(
      'tasks',
      {
        homeSuggestions: function TaskSuggestions({ report }: SuggestionSourceProps) {
          useEffect(() => {
            report([suggestion]);
          }, [report]);
          return null;
        },
      },
      withBox(),
    );
    await openHome({ modules });
    const chips = await screen.findByRole('group', { name: 'Suggested for you' });
    expect(within(chips).getByRole('button', { name: /^Start on T-9/ })).toBeVisible();
    await openList('Jump back in');
    expect(screen.queryByRole('group', { name: 'Suggested for you' })).toBeNull();
    await userEvent.click(await findWord('Jump back in'));
    expect(await screen.findByRole('group', { name: 'Suggested for you' })).toBeVisible();
  });

  it('H4 closes the open list with Esc and puts the focus on its word', async () => {
    await openHome({ modules: withBox() });
    await openList('Needs you');
    await userEvent.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('region', { name: 'Needs you' })).toBeNull();
    });
    await waitFor(async () => {
      expect(await findWord('Needs you')).toHaveFocus();
    });
  });

  it('H4 leaves the list open when Esc belongs to the palette', async () => {
    await openHome({ modules: withBox() });
    await openList('Needs you');
    act(() => {
      usePaletteStore.getState().openPalette();
    });
    const dialog = await screen.findByRole('dialog');
    await userEvent.keyboard('{Escape}');
    await waitFor(() => {
      expect(dialog).not.toBeInTheDocument();
    });
    expect(screen.getByRole('region', { name: 'Needs you' })).toBeVisible();
  });

  it('H4 leaves the list open when Esc is the box’s own (a handler that prevents the default)', async () => {
    const modules = withModule('threads', {
      launch: [
        fixtureMode('one', {
          Controls: () => (
            <input
              aria-label="Own Esc"
              onKeyDown={(event) => {
                if (event.key === 'Escape') event.preventDefault();
              }}
            />
          ),
        }),
      ],
    });
    await openHome({ modules });
    await openList('Needs you');
    await userEvent.click(await screen.findByRole('textbox', { name: 'Own Esc' }));
    await userEvent.keyboard('{Escape}');
    expect(screen.getByRole('region', { name: 'Needs you' })).toBeVisible();
  });

  it('H5 has every list closed on arrival when there is a box', async () => {
    await openHome({ modules: withBox() });
    await screen.findByRole('region', { name: 'Mode one' });
    await findWord('Needs you');
    expect(screen.queryByRole('region', { name: /Needs you|Jump back in|Live now/ })).toBeNull();
    for (const w of document.querySelectorAll('.lp-word'))
      expect(w).toHaveAttribute('aria-expanded', 'false');
  });

  it('H5 leads with Needs you, open, when there is no box; once closed it stays closed', async () => {
    seed({ title: 'Read the brief' });
    const modules = withModule('threads', {
      launch: [fixtureMode('one', { useAvailability: () => ({ available: false }) })],
    });
    const { container } = await openHome({ modules, role: 'guest' });
    const list = await screen.findByRole('region', { name: 'Needs you' });
    expect(await within(list).findByText('Read the brief')).toBeVisible();
    expect(column(container)).toHaveClass('nobox');
    await userEvent.click(await findWord('Needs you'));
    await waitFor(() => {
      expect(screen.queryByRole('region', { name: 'Needs you' })).toBeNull();
    });
    await act(async () => {
      await invalidateInbox();
    });
    expect(screen.queryByRole('region', { name: 'Needs you' })).toBeNull();
  });

  it('H6 shows a failed read with Retry inside its list while the box and the other words stand', async () => {
    seed({ title: 'Previously visible' });
    await openHome({ modules: withBox() });
    const list = await openList('Needs you');
    expect(await within(list).findByText('Previously visible')).toBeVisible();
    server.use(http.get('/api/v1/inbox/items', () => new HttpResponse(null, { status: 403 })));
    await act(async () => {
      await invalidateInbox();
    });
    expect(await within(list).findByRole('alert')).toHaveTextContent("Couldn't load items");
    expect(screen.getByRole('textbox', { name: 'Describe one' })).toBeVisible();
    expect(await findWord('Live now')).toBeVisible();
    server.resetHandlers();
    await userEvent.click(within(list).getByRole('button', { name: 'Retry' }));
    expect(await within(list).findByText('Previously visible')).toBeVisible();
  });

  it('H7 sends no request when a list opens: the reads run with Home', async () => {
    seed({ title: 'One thing' });
    await openHome({ modules: withBox() });
    await waitFor(() => {
      expect(wordLabels()[0]).toBe('Needs you 1');
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 100));
    });
    const before = requests.length;
    await openList('Needs you');
    await openList('Jump back in');
    await openList('Live now');
    // The names of the people on the rows resolve as they show; no list is read again.
    expect(requests.slice(before).filter((url) => !url.includes('/users:batchGet'))).toEqual([]);
  });

  it('H8 stands inside the read-only wrapper under the banner in an archived project', async () => {
    initProjects({
      ...mockBootstrap,
      isolation: true,
      projects: [
        {
          id: '019a0000-0000-7000-8000-000000000001',
          slug: 'default',
          name: 'Acme',
          role: 'member' as const,
          modules: [],
        },
      ],
    });
    server.use(
      http.get('/api/v1/projects/:slug', () =>
        HttpResponse.json({
          id: '019a0000-0000-7000-8000-0000000000aa',
          slug: 'orchard',
          name: 'Orchard',
          description: '',
          currency: 'USD',
          status: 'archived',
          created_at: '2026-10-01T00:00:00Z',
          updated_at: '2026-10-01T00:00:00Z',
          version: 1,
        }),
      ),
    );
    try {
      const { container } = await openHomeAt('/orchard', { role: 'admin' });
      expect(await screen.findByText(/Orchard is archived/)).toBeVisible();
      await waitFor(() => {
        expect(container.querySelector('main > .prj-ro > .lp-outer')).not.toBeNull();
      });
    } finally {
      resetProjects();
    }
  });
});

describe('Home: the box and its modes (SHL-FR-141)', () => {
  it('draws the box with the only available mode, with no mode switch', async () => {
    await openHome({ modules: withBox() });
    const box = await screen.findByRole('region', { name: 'Mode one' });
    const input = within(box).getByRole('textbox', { name: 'Describe one' });
    expect(input).toHaveAttribute('placeholder', 'Placeholder of one');
    expect(input).toHaveAttribute('rows', '2');
    expect(await within(box).findByText('Chips of one')).toBeVisible();
    expect(within(box).queryByRole('group', { name: 'Mode' })).toBeNull();
    expect(within(box).getByRole('button', { name: 'Send' })).toBeDisabled();
  });

  it('hides the box when no mode is available', async () => {
    const modules = withModule('threads', {
      launch: [fixtureMode('one', { useAvailability: () => ({ available: false }) })],
    });
    await openHome({ modules });
    await findWord('Needs you');
    expect(screen.queryByRole('textbox', { name: 'Describe one' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Send' })).toBeNull();
  });

  it('hides the box when the module of the only mode is gated off', async () => {
    const modules = withModule(
      'crm',
      { launch: [fixtureMode('one')] },
      createFixtureModules({ crmFeature: true }),
    );
    await openHome({ modules });
    await findWord('Needs you');
    expect(screen.queryByRole('textbox', { name: 'Describe one' })).toBeNull();
  });

  it('waits for a mode that is still deciding, then draws the box', async () => {
    let pending = true;
    const listeners = new Set<() => void>();
    const subscribe = (listener: () => void) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    };
    const useAvailability = () =>
      useSyncExternalStore(subscribe, () => pending)
        ? { available: false, pending: true }
        : { available: true };
    const modules = withModule('threads', { launch: [fixtureMode('one', { useAvailability })] });
    const view = await openHome({ modules });
    await findWord('Needs you');
    const box = within(required(view.container.querySelector<HTMLElement>('[data-home-box]')));
    expect(box.getByRole('status')).toHaveTextContent(/Loading/);
    expect(screen.queryByRole('textbox', { name: 'Describe one' })).toBeNull();
    // While the box decides, Needs you does not lead.
    expect(screen.queryByRole('region', { name: 'Needs you' })).toBeNull();
    act(() => {
      pending = false;
      for (const listener of listeners) listener();
    });
    expect(await screen.findByRole('textbox', { name: 'Describe one' })).toBeVisible();
  });

  it('says so with Retry when a mode could not decide and no other mode is available', async () => {
    const retry = vi.fn();
    const failing = fixtureMode('one', {
      useAvailability: () => ({ available: false, reason: 'read failed', retry }),
    });
    const modules = withModule('threads', { launch: [failing] });
    await openHome({ modules });
    const box = required(document.querySelector<HTMLElement>('[data-home-box]'));
    expect(await within(box).findByRole('alert')).toHaveTextContent("Couldn't load the box");
    await userEvent.click(within(box).getByRole('button', { name: 'Retry' }));
    expect(retry).toHaveBeenCalledTimes(1);
  });

  it('draws the available mode when another one could not decide', async () => {
    const failing = fixtureMode('two', {
      priority: 3,
      useAvailability: () => ({ available: false, retry: vi.fn() }),
    });
    const modules = withModule('threads', { launch: [fixtureMode('one'), failing] });
    await openHome({ modules });
    expect(await screen.findByRole('textbox', { name: 'Describe one' })).toBeVisible();
    const box = required(document.querySelector<HTMLElement>('[data-home-box]'));
    expect(within(box).queryByRole('alert')).toBeNull();
  });

  it('drops the mode of a module that is off in the current project (PJ2 D5a)', async () => {
    const project = (slug: string, off: readonly string[]) => ({
      id: `019a0000-0000-7000-8000-00000000000${slug === 'default' ? '1' : '2'}`,
      slug,
      name: slug,
      role: 'member' as const,
      modules: ['threads'].map((id) => ({ id, enabled: !off.includes(id) })),
    });
    initProjects({
      ...mockBootstrap,
      isolation: true,
      projects: [project('default', []), project('halcyon', ['threads'])],
    });
    try {
      const { router } = await openHomeAt('/default', { modules: withBox() });
      expect(await screen.findByRole('textbox', { name: 'Describe one' })).toBeVisible();
      router.history.push('/halcyon');
      await waitFor(() => {
        expect(screen.queryByRole('textbox', { name: 'Describe one' })).toBeNull();
      });
      expect(await findWord('Needs you')).toBeVisible();
    } finally {
      resetProjects();
    }
  });

  it('fails alone: controls that throw show the box error while the words stand', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const modules = withModule('threads', {
      launch: [
        fixtureMode('one', {
          Controls: () => {
            throw new Error('Fixture controls failure');
          },
        }),
      ],
    });
    await openHome({ modules });
    const box = required(document.querySelector<HTMLElement>('[data-home-box]'));
    expect(await within(box).findByRole('alert')).toHaveTextContent("Couldn't load");
    expect(within(box).getByRole('button', { name: 'Retry' })).toBeVisible();
    expect(await findWord('Needs you')).toBeVisible();
  });
});

describe('Home: guests and administrators (PRD-00 §11, plan E13)', () => {
  it('sends no checklist request for a member', async () => {
    await openHome({ role: 'member' });
    await findWord('Needs you');
    expect(
      requests.filter((url) => new URL(url).pathname.startsWith('/api/v1/admin/instance')),
    ).toEqual([]);
  });

  it('gives a guest their own Needs you, no Jump back in and the box only with a mode they have', async () => {
    const modules = withModule('threads', {
      launch: [
        fixtureMode('one', {
          useAvailability: () => ({ available: false, reason: 'guests start nothing here' }),
        }),
      ],
    });
    await openHome({ modules, role: 'guest' });
    expect(await screen.findByRole('region', { name: 'Needs you' })).toBeVisible();
    expect(screen.queryByRole('textbox', { name: 'Describe one' })).toBeNull();
    expect(queryWord('Finish setting up')).toBeNull();
    expect(queryWord('Jump back in')).toBeNull();
    expect(
      requests.filter((url) => new URL(url).pathname.startsWith('/api/v1/admin/instance')),
    ).toEqual([]);
  });

  it('gives a guest the box when a mode is available to them', async () => {
    await openHome({ modules: withBox(), role: 'guest' });
    expect(await screen.findByRole('textbox', { name: 'Describe one' })).toBeVisible();
  });
});

describe('Home: accessibility and requests', () => {
  it('has no serious accessibility violations, closed and with Needs you open', async () => {
    seed({ title: 'Check the sample', severity: 'bad' });
    const { container } = await openHome({ modules: withBox() });
    await screen.findByRole('textbox', { name: 'Describe one' });
    await findWord('Needs you');
    expect(screen.getAllByRole('banner')).toHaveLength(1);
    expect(await runAxe(container)).toEqual([]);
    const list = await openList('Needs you');
    await within(list).findByText('Check the sample');
    expect(await runAxe(container)).toEqual([]);
  });

  it('requests each distinct URL once on mount (PF-30)', async () => {
    const calls: Promise<string>[] = [];
    const listener = ({ request }: { request: Request }) => {
      const url = new URL(request.url);
      const body = request.method === 'GET' ? Promise.resolve('') : request.clone().text();
      calls.push(body.then((text) => `${request.method} ${url.pathname}${url.search} ${text}`));
    };
    server.events.on('request:start', listener);
    try {
      await openHome();
      await findWord('Needs you');
      await act(async () => {
        await new Promise((r) => setTimeout(r, 300));
      });
    } finally {
      server.events.removeListener('request:start', listener);
    }
    const seen = await Promise.all(calls);
    expect(seen.some((c) => c.startsWith('GET /api/v1/inbox/items'))).toBe(true);
    expect(new Set(seen).size).toBe(seen.length);
  });
});
