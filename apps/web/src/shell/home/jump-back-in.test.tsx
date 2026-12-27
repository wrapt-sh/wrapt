import type { Visit } from '@wrapt/api-client/platform';
import { ApiError } from '@wrapt/api-client/query';
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { delay, http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { getDataLayer, setDataLayer } from '@/data/current';
import { setModuleApi } from '@/data/module-api';
import { handlers } from '@/mocks/handlers';
import { resetMockInbox } from '@/mocks/inbox';
import { resetMockState } from '@/mocks/state';
import { mockBootstrap } from '@/shell/mocks/user';
import { initProjects, resetProjects } from '@/shell/projects/store';
import { unavailableRef, type RefResolver, type ResolvedRef } from '@/shell/refs/types';
import { signInMock } from '@/shell/states/test-harness';
import { deferred } from '@/test/data-layer';
import { createFixtureServices } from '@/test/fixtures/services';
import { findWord, openList, queryWord } from '@/test/home/words';
import { renderApp } from '@/test/render-app';
import { visitedAgo } from './JumpBackIn';

/*
 * Home's Jump back in (HL5 and E8, E13; PRD-00
 * SHL-FR-145; mockup `vHome` `.lp-p-jump`): the five items the person opened most recently in the
 * current project, from `GET /api/v1/me/visits`, each resolved again through the shell's
 * `RefResolver` and shown with its key, title and relative time. An unavailable ref is skipped;
 * guests have no Jump back in.
 */

const NOW = new Date('2026-10-20T10:00:00Z');
const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const ago = (ms: number) => new Date(NOW.getTime() - ms).toISOString();

const server = setupServer(...handlers);
const visitRequests: URL[] = [];
let signed: ReturnType<typeof signInMock>;

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
  server.events.on('request:start', ({ request }) => {
    const url = new URL(request.url);
    if (url.pathname === '/api/v1/me/visits' && request.method === 'GET') visitRequests.push(url);
  });
});
afterAll(() => {
  server.close();
});
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(NOW);
  localStorage.clear();
  sessionStorage.clear();
  resetMockState();
  resetMockInbox();
  signed = signInMock();
  setModuleApi(signed.api);
  visitRequests.length = 0;
});
afterEach(() => {
  getDataLayer().dispose();
  getDataLayer().queryClient.clear();
  setDataLayer(undefined);
  setModuleApi(undefined);
  server.resetHandlers();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

/** The visits the server answers, newest first, whatever the query asks. */
function serveVisits(items: readonly Visit[]) {
  server.use(http.get('/api/v1/me/visits', () => HttpResponse.json({ items })));
}

const active = (ref: string, title: string): ResolvedRef => ({
  ref,
  canonical_ref: ref,
  id: ref,
  module: 'tasks',
  entity_type: 'task',
  title,
  chip_state: 'todo',
  state: 'active',
  url: `/tasks/${ref}`,
});

/** A resolver over a fixed table: what is not in it is `unavailable`, as the server answers. */
function resolverOf(table: Record<string, ResolvedRef | Error>): RefResolver {
  return {
    resolve: (ref) => {
      const answer = table[ref];
      if (answer instanceof Error) return Promise.reject(answer);
      return Promise.resolve(answer ?? unavailableRef(ref));
    },
  };
}

interface Options {
  role?: 'admin' | 'member' | 'guest';
  refs?: RefResolver;
  url?: string;
}
function openHome({ role = 'member', refs, url = '/' }: Options = {}) {
  const services = createFixtureServices({ api: signed.api, role });
  services.bootstrap = {
    ...services.bootstrap,
    user: { ...services.bootstrap.user, timezone: 'UTC' },
    preferences: { ...services.bootstrap.preferences, time_zone: 'UTC' },
  };
  if (refs) services.refs = refs;
  return renderApp(url, { services });
}

const panel = () => openList('Jump back in');
/** Each row's key, title and time, as the person reads them. */
async function rows() {
  const region = await panel();
  await waitFor(() => {
    expect(within(region).queryByRole('status')).toBeNull();
  });
  return within(region)
    .queryAllByRole('listitem')
    .map((item) => [
      item.querySelector('[data-jump-key]')?.textContent.replace(/\s*·\s*$/, ''),
      item.querySelector('[data-jump-title]')?.textContent,
      item.querySelector('time')?.textContent,
    ]);
}

describe('Home: Jump back in (SHL-FR-145, plan HL5)', () => {
  it('shows the five most recent in the order of the visits, each with its key, title and relative time', async () => {
    serveVisits([
      { ref: 'T-1', visited_at: ago(20 * 1000) },
      { ref: 'T-2', visited_at: ago(12 * MINUTE) },
      { ref: 'T-3', visited_at: ago(HOUR + 5 * MINUTE) },
      { ref: 'T-4', visited_at: ago(26 * HOUR) },
      { ref: 'T-5', visited_at: ago(3 * 24 * HOUR) },
      { ref: 'T-6', visited_at: ago(4 * 24 * HOUR) },
    ]);
    const refs = resolverOf({
      'T-1': active('T-1', 'Prep the Kestrel intro'),
      'T-2': active('T-2', 'Extend AB-14 to 21 days'),
      'T-3': active('T-3', 'Pricing page: annual billing as the default'),
      'T-4': active('T-4', 'Send the SOC 2 summary to Halcyon Pay'),
      'T-5': active('T-5', 'Rotate the shared account on rate limit'),
      'T-6': active('T-6', 'Older than the five'),
    });
    await openHome({ refs });
    expect(await rows()).toEqual([
      ['T-1', 'Prep the Kestrel intro', 'now'],
      ['T-2', 'Extend AB-14 to 21 days', '12 min'],
      ['T-3', 'Pricing page: annual billing as the default', '1 h'],
      ['T-4', 'Send the SOC 2 summary to Halcyon Pay', 'yesterday'],
      ['T-5', 'Rotate the shared account on rate limit', '3 d'],
    ]);
    expect(visitRequests).toHaveLength(1);
    expect(visitRequests[0]?.searchParams.get('limit')).toBe('8');
    const time = (await panel()).querySelector('time');
    expect(time).toHaveAttribute('datetime', ago(20 * 1000));
    // The word says how many rows; each row has the icon of its module.
    expect(await findWord('Jump back in')).toHaveAccessibleName('Jump back in 5');
    for (const item of within(await panel()).getAllByRole('listitem'))
      expect(item.querySelector('.lp-it-m > svg[data-slot="icon"]')).not.toBeNull();
  });

  it('skips a ref that is unavailable or no longer readable, and the next one fills its place', async () => {
    serveVisits([
      { ref: 'T-1', visited_at: ago(1 * HOUR) },
      { ref: 'T-2', visited_at: ago(2 * HOUR) },
      { ref: 'C-41', visited_at: ago(3 * HOUR) },
      { ref: 'T-3', visited_at: ago(4 * HOUR) },
      { ref: 'T-12', visited_at: ago(5 * HOUR) },
      { ref: 'T-4', visited_at: ago(6 * HOUR) },
      { ref: 'T-5', visited_at: ago(7 * HOUR) },
      { ref: 'T-6', visited_at: ago(8 * HOUR) },
    ]);
    const refs = resolverOf({
      'T-1': active('T-1', 'One'),
      // T-2 is gone or invisible: unavailable.
      'C-41': { ...unavailableRef('C-41'), module: 'crm', state: 'restricted' },
      'T-3': active('T-3', 'Three'),
      'T-12': { ...unavailableRef('T-12'), module: 'tasks', state: 'deleted' },
      'T-4': active('T-4', 'Four'),
      'T-5': active('T-5', 'Five'),
      'T-6': active('T-6', 'Six'),
    });
    await openHome({ refs });
    expect((await rows()).map(([key]) => key)).toEqual(['T-1', 'T-3', 'T-4', 'T-5', 'T-6']);
    expect(screen.queryByText('T-2')).toBeNull();
  });

  it('shows an entity once when an older visit reached it through an alias', async () => {
    serveVisits([
      { ref: 'T-1', visited_at: ago(HOUR) },
      { ref: 'T-9', visited_at: ago(2 * HOUR) },
      { ref: 'T-2', visited_at: ago(3 * HOUR) },
    ]);
    const refs = resolverOf({
      'T-1': active('T-1', 'One'),
      'T-9': { ...active('T-9', 'One'), canonical_ref: 'T-1', redirected_from: 'T-9' },
      'T-2': active('T-2', 'Two'),
    });
    await openHome({ refs });
    expect((await rows()).map(([key]) => key)).toEqual(['T-1', 'T-2']);
  });

  it("does not show another project's visits: it asks for the current project's", async () => {
    const project = (n: string, slug: string) => ({
      id: `019a0000-0000-7000-8000-00000000000${n}`,
      slug,
      name: slug,
      role: 'member' as const,
      modules: [],
    });
    initProjects({
      ...mockBootstrap,
      isolation: true,
      projects: [project('1', 'default'), project('2', 'halcyon')],
    });
    // The server files each visit under its entity's project and narrows by `project`.
    const byProject: Record<string, Visit[]> = {
      default: [{ ref: 'T-1', visited_at: ago(HOUR) }],
      halcyon: [{ ref: 'T-2', visited_at: ago(2 * HOUR) }],
    };
    server.use(
      http.get('/api/v1/me/visits', ({ request }) => {
        const slug = new URL(request.url).searchParams.get('project');
        const items = slug === null ? Object.values(byProject).flat() : (byProject[slug] ?? []);
        return HttpResponse.json({ items });
      }),
    );
    const refs = resolverOf({
      'T-1': active('T-1', 'Acme work'),
      'T-2': active('T-2', 'Halcyon work'),
    });
    try {
      const { router } = await openHome({ refs, url: '/default' });
      expect(await rows()).toEqual([['T-1', 'Acme work', '1 h']]);
      expect(visitRequests.map((url) => url.searchParams.get('project'))).toEqual(['default']);
      expect(screen.queryByText('Halcyon work')).toBeNull();
      router.history.push('/halcyon');
      await waitFor(() => {
        expect(screen.queryByText('Acme work')).toBeNull();
      });
      // The project's Home is a new screen: open the list again.
      expect(await within(await panel()).findByText('Halcyon work')).toBeVisible();
      expect(await rows()).toEqual([['T-2', 'Halcyon work', '2 h']]);
      expect(visitRequests.map((url) => url.searchParams.get('project'))).toEqual([
        'default',
        'halcyon',
      ]);
      expect(screen.queryByText('Acme work')).toBeNull();
    } finally {
      resetProjects();
    }
  });

  it('says "Items you open will show here." when the person has opened nothing', async () => {
    serveVisits([]);
    await openHome();
    const region = await panel();
    expect(await within(region).findByText('Items you open will show here.')).toBeVisible();
    expect(within(region).queryByRole('listitem')).toBeNull();
  });

  it('shows the empty state when none of the visits is available any more', async () => {
    serveVisits([{ ref: 'T-2', visited_at: ago(HOUR) }]);
    await openHome({ refs: resolverOf({}) });
    expect(await within(await panel()).findByText('Items you open will show here.')).toBeVisible();
  });

  it('is hidden for a guest, who has no visits, and asks for none', async () => {
    serveVisits([{ ref: 'T-1', visited_at: ago(HOUR) }]);
    await openHome({ role: 'guest', refs: resolverOf({ 'T-1': active('T-1', 'One') }) });
    expect(await findWord('Needs you')).toBeVisible();
    await act(async () => {
      await new Promise((r) => setTimeout(r, 50));
    });
    expect(queryWord('Jump back in')).toBeNull();
    expect(visitRequests).toEqual([]);
  });

  it('is hidden when the server refuses the person visits (no access, as for a guest)', async () => {
    server.use(http.get('/api/v1/me/visits', () => new HttpResponse(null, { status: 403 })));
    await openHome();
    expect(await findWord('Needs you')).toBeVisible();
    await waitFor(() => {
      expect(visitRequests).toHaveLength(1);
    });
    await waitFor(() => {
      expect(queryWord('Jump back in')).toBeNull();
    });
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('is the word after Needs you, and its list opens above the row', async () => {
    serveVisits([]);
    await openHome();
    const needs = await findWord('Needs you');
    const word = await findWord('Jump back in');
    expect(needs.compareDocumentPosition(word) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    const jump = await panel();
    expect(jump).toHaveClass('lp-fold');
    expect(jump.compareDocumentPosition(word) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it('opens a row in the peek, as any link to an entity does', async () => {
    serveVisits([{ ref: 'T-205', visited_at: ago(HOUR) }]);
    const { router } = await openHome({
      refs: resolverOf({ 'T-205': active('T-205', 'Prep Kestrel intro') }),
    });
    const region = await panel();
    const link = await within(region).findByRole('link', { name: /Prep Kestrel intro/ });
    expect(link).toHaveAttribute('href', '/r/T-205');
    await userEvent.click(link);
    await waitFor(() => {
      expect((router.state.location.search as { peek?: string }).peek).toBe('T-205');
    });
  });

  it('shows skeletons while it loads', async () => {
    server.use(
      http.get('/api/v1/me/visits', async () => {
        await delay(400);
        return HttpResponse.json({ items: [] });
      }),
    );
    await openHome();
    const region = await panel();
    expect(within(region).getByRole('status')).toHaveTextContent(/Loading/);
    expect(await within(region).findByText('Items you open will show here.')).toBeVisible();
  });

  it('fails alone: an error with Retry stays inside Jump back in while the other words stand', async () => {
    server.use(http.get('/api/v1/me/visits', () => new HttpResponse(null, { status: 422 })));
    await openHome({ refs: resolverOf({ 'T-1': active('T-1', 'One') }) });
    const region = await panel();
    expect(await within(region).findByRole('alert')).toHaveTextContent(
      "Couldn't load recent items",
    );
    expect(await findWord('Needs you')).toBeVisible();
    serveVisits([{ ref: 'T-1', visited_at: ago(HOUR) }]);
    await userEvent.click(within(region).getByRole('button', { name: 'Retry' }));
    expect(await within(region).findByText('One')).toBeVisible();
  });

  it('says it could not load when no visit could be resolved, rather than that there are none', async () => {
    serveVisits([{ ref: 'T-1', visited_at: ago(HOUR) }]);
    const failure = new ApiError({ kind: 'validation', status: 422, message: 'Fixture failure' });
    await openHome({ refs: resolverOf({ 'T-1': failure }) });
    const region = await panel();
    expect(await within(region).findByRole('alert')).toHaveTextContent(
      "Couldn't load recent items",
    );
    expect(within(region).queryByText('Items you open will show here.')).toBeNull();
  });
});

describe('Home: Jump back in stays current', () => {
  it.each([
    ['the authorization generation advances (a quarantine)', 'generation'],
    ['a resync reports an access change', 'resync'],
  ] as const)('never shows a title resolved before %s', async (_name, change) => {
    serveVisits([{ ref: 'T-1', visited_at: ago(HOUR) }]);
    const first = deferred<ResolvedRef>();
    let calls = 0;
    const refs: RefResolver = {
      resolve: (ref) => {
        calls += 1;
        // The first answer is from before the change; every later one sees the access now.
        if (calls === 1) return first.promise;
        return Promise.resolve({ ...unavailableRef(ref), module: 'tasks', state: 'restricted' });
      },
    };
    await openHome({ refs });
    await panel();
    await waitFor(() => {
      expect(calls).toBe(1);
    });
    await act(async () => {
      if (change === 'generation') getDataLayer().generation.advance();
      else getDataLayer().accessChanged();
      await Promise.resolve();
    });
    await act(async () => {
      first.resolve(active('T-1', 'Title from before the change'));
      await first.promise;
    });
    expect(await within(await panel()).findByText('Items you open will show here.')).toBeVisible();
    expect(screen.queryByText('Title from before the change')).toBeNull();
    expect(calls).toBeGreaterThan(1);
  });

  it('drops the titles it shows when access changes, and reads them again', async () => {
    serveVisits([{ ref: 'T-1', visited_at: ago(HOUR) }]);
    let readable = true;
    const refs: RefResolver = {
      resolve: (ref) =>
        Promise.resolve(
          readable
            ? active(ref, 'Readable before')
            : { ...unavailableRef(ref), module: 'tasks', state: 'restricted' },
        ),
    };
    await openHome({ refs });
    expect(await within(await panel()).findByText('Readable before')).toBeVisible();
    readable = false;
    await act(async () => {
      getDataLayer().accessChanged();
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(screen.queryByText('Readable before')).toBeNull();
    });
    expect(await within(await panel()).findByText('Items you open will show here.')).toBeVisible();
  });

  it('reads the list again when the person opens an item in a peek without leaving Home', async () => {
    const items: Visit[] = [
      { ref: 'T-1', visited_at: ago(HOUR) },
      { ref: 'T-2', visited_at: ago(2 * HOUR) },
    ];
    server.use(
      http.get('/api/v1/me/visits', () => HttpResponse.json({ items })),
      http.post('/api/v1/me/visits', async ({ request }) => {
        const { ref } = (await request.json()) as { ref: string };
        const at = items.findIndex((visit) => visit.ref === ref);
        if (at >= 0) items.splice(at, 1);
        items.unshift({ ref, visited_at: NOW.toISOString() });
        return new HttpResponse(null, { status: 204 });
      }),
    );
    const refs = resolverOf({ 'T-1': active('T-1', 'One'), 'T-2': active('T-2', 'Two') });
    const { router } = await openHome({ refs });
    expect((await rows()).map(([key]) => key)).toEqual(['T-1', 'T-2']);
    await userEvent.click(within(await panel()).getByRole('link', { name: /Two/ }));
    await waitFor(() => {
      expect((router.state.location.search as { peek?: string }).peek).toBe('T-2');
    });
    // The peek is open over Home, which is out of the accessibility tree: read the panel's DOM.
    await waitFor(() => {
      const section = document.querySelector('#lp-fold');
      const shown = [...(section?.querySelectorAll('li') ?? [])].map((item) => [
        item.querySelector('[data-jump-key]')?.textContent.replace(/\s*·\s*$/, ''),
        item.querySelector('[data-jump-title]')?.textContent,
        item.querySelector('time')?.textContent,
      ]);
      expect(shown).toEqual([
        ['T-2', 'Two', 'now'],
        ['T-1', 'One', '1 h'],
      ]);
    });
  });
});

describe('visitedAgo: the relative time of a visit (SHL-FR-145)', () => {
  const at = (iso: string) => new Date(iso);
  it.each([
    ['2026-10-20T09:59:30Z', 'now'],
    ['2026-10-20T09:59:00Z', '1 min'],
    ['2026-10-20T09:01:00Z', '59 min'],
    ['2026-10-20T09:00:00Z', '1 h'],
    ['2026-10-19T10:00:01Z', '23 h'],
    ['2026-10-19T10:00:00Z', 'yesterday'],
    ['2026-10-19T00:00:00Z', 'yesterday'],
    ['2026-10-18T23:59:00Z', '2 d'],
    ['2026-10-14T10:00:00Z', '6 d'],
    ['2026-10-13T10:00:00Z', 'Oct 13'],
    ['2025-12-31T10:00:00Z', 'Dec 31, 2025'],
    ['2026-10-20T10:05:00Z', 'now'],
  ])('a visit at %s is "%s" at 10:00 UTC', (visited, text) => {
    expect(visitedAgo(visited, at('2026-10-20T10:00:00Z'), 'UTC')).toBe(text);
  });

  it("counts calendar days in the person's time zone", () => {
    // 01:30 in Tokyo on the 21st; the visit was 23:00 on the 19th there (26.5 h earlier).
    expect(visitedAgo('2026-10-19T14:00:00Z', at('2026-10-20T16:30:00Z'), 'Asia/Tokyo')).toBe(
      '2 d',
    );
    expect(visitedAgo('2026-10-19T14:00:00Z', at('2026-10-20T16:30:00Z'), 'UTC')).toBe('yesterday');
  });

  it("falls back to the device's zone for a zone Intl does not know", () => {
    expect(visitedAgo('2026-10-20T09:00:00Z', at('2026-10-20T10:00:00Z'), 'Not/AZone')).toBe('1 h');
  });
});
