import { beforeEach, describe, expect, it, vi } from 'vitest';
import { buildNav } from '@/shell/nav/model';
import { NAV } from '@/shell/nav.config';
import { ApiError } from '@wrapt/api-client/query';
import { createStubApi, type PlatformApi } from '@/data/api';
import { createLocalPrefs, moveLocalRecents, RECENT_KEY } from '@/shell/prefs';
import type { RefResolver, ResolvedRef } from '@/shell/refs/types';
import type { Command, CommandContext } from '@/shell/sdk';
import { createMockRefResolver } from '@/shell/mocks/resolver';
import { createMockSearchProvider } from '@/shell/mocks/search';
import { createFixtureServices, fixtureUser } from '@/test/fixtures/services';
import { createAsyncRunner } from '../async';
import { createGlobalCommands, searchCommand } from '../global-commands';
import { composeGroups, parseQuery } from '../model';
import { collectCommands, matchCommands, pageItems, type CommandEntry } from './commands';
import { visibleKinds } from '@/shell/gating';
import { entityGroups, searchEntities } from './entities';
import { exactRefOf, pendingExactRow, resolveExactRow } from './exact-ref';
import { filterNavigation, navigationRows } from './navigation';
import { filterRecent, loadRecentRows, visitsSource, type RecentSource } from './recent';

const ctx: CommandContext = {
  route: '/tasks',
  refsInView: [],
  selection: [],
  user: { id: 'u-member', role: 'member' },
};
const signal = new AbortController().signal;

const deps = () => ({
  setTheme: vi.fn(),
  openHelp: vi.fn(),
  singleKeyOn: vi.fn(() => true),
  setSingleKey: vi.fn(),
  copyLink: vi.fn(() => Promise.resolve()),
});
const entries = (commands: Command[], group = 'General'): CommandEntry[] =>
  commands.map((command) => ({ command, group }));

beforeEach(() => {
  localStorage.clear();
});

describe('Command types', () => {
  it('href is an in-app path', () => {
    const ok: Command = { id: 'x.a', title: 'A', href: '/inbox' };
    // @ts-expect-error -- an absolute URL is not an in-app path
    const bad: Command = { id: 'x.b', title: 'B', href: 'https://evil.example/x' };
    // @ts-expect-error -- neither is a relative path
    const bad2: Command = { id: 'x.c', title: 'C', href: 'inbox' };
    expect([ok, bad, bad2]).toHaveLength(3);
  });
});

describe('global commands', () => {
  it('lists theme (a sub-page), settings, shortcuts, the single-key switch and copy link', () => {
    const commands = createGlobalCommands(deps());
    expect(commands.map((c) => c.title)).toEqual([
      'Switch theme…',
      'Settings',
      'Keyboard shortcuts',
      'Turn single-key shortcuts off',
      'Copy link of the current page',
    ]);
    expect(commands.find((c) => c.id === 'shell.settings')?.href).toBe('/settings');
  });

  it('Switch theme… has System, Light and Dark; each one applies its preference', async () => {
    const d = deps();
    const theme = createGlobalCommands(d).find((c) => c.id === 'shell.theme');
    const children = await theme?.children?.(ctx, { signal: new AbortController().signal });
    expect(children?.map((c) => c.title)).toEqual(['System', 'Light', 'Dark']);
    await children?.[2]?.run?.(ctx);
    expect(d.setTheme).toHaveBeenCalledWith('dark');
  });

  it('Keyboard shortcuts opens the help sheet', () => {
    const d = deps();
    void createGlobalCommands(d)
      .find((c) => c.id === 'shell.shortcuts')
      ?.run?.(ctx);
    expect(d.openHelp).toHaveBeenCalled();
  });

  it('the single-key command says what it does and flips the switch', () => {
    const d = deps();
    d.singleKeyOn.mockReturnValue(false);
    const command = createGlobalCommands(d).find((c) => c.id === 'shell.single-key');
    expect(command?.title).toBe('Turn single-key shortcuts on');
    void command?.run?.(ctx);
    expect(d.setSingleKey).toHaveBeenCalledWith(true);
  });

  it('Copy link runs the copy and passes its failure on', async () => {
    const d = deps();
    d.copyLink.mockRejectedValue(new Error('denied'));
    const copy = createGlobalCommands(d).find((c) => c.id === 'shell.copy-link');
    await expect(copy?.run?.(ctx)).rejects.toThrow('denied');
  });

  it('Search for "…" opens /search?q= with the query encoded; none for an empty query', () => {
    expect(searchCommand('  ')).toBeUndefined();
    const command = searchCommand('pricing & page');
    expect(command?.title).toBe('Search for "pricing & page"');
    expect(command?.href).toBe('/search?q=pricing%20%26%20page');
  });
});

describe('collecting commands', () => {
  const mk = (id: string, extra: Partial<Command> = {}): Command => ({
    id,
    title: id,
    href: '/inbox',
    ...extra,
  });

  it('merges globals, manifest commands and contextual commands, labelled by group', () => {
    const result = collectCommands(
      {
        globals: [mk('shell.a')],
        manifest: [{ label: 'Tasks', commands: [mk('tasks.new')] }],
        contextual: [mk('page.x')],
      },
      ctx,
    );
    expect(result.map((e) => [e.command.id, e.group])).toEqual([
      ['shell.a', 'General'],
      ['tasks.new', 'Tasks'],
      ['page.x', 'Commands'],
    ]);
  });

  it('honours when(ctx), and a throwing when hides the command', () => {
    const result = collectCommands(
      {
        globals: [
          mk('a.admin', { when: (c) => c.user.role === 'admin' }),
          mk('a.member', { when: (c) => c.user.role === 'member' }),
          mk('a.boom', {
            when: () => {
              throw new Error('boom');
            },
          }),
        ],
        manifest: [],
        contextual: [],
      },
      ctx,
    );
    expect(result.map((e) => e.command.id)).toEqual(['a.member']);
  });

  it('a manifest group label overrides the module label', () => {
    const result = collectCommands(
      {
        globals: [],
        manifest: [{ label: 'Tasks', commands: [mk('tasks.new', { group: 'Create' })] }],
        contextual: [],
      },
      ctx,
    );
    expect(result[0]?.group).toBe('Create');
  });

  it('duplicate ids throw in development, across sources', () => {
    expect(() =>
      collectCommands(
        {
          globals: [mk('shell.a')],
          manifest: [{ label: 'T', commands: [mk('shell.a')] }],
          contextual: [],
        },
        ctx,
      ),
    ).toThrow(/Duplicate command id "shell.a"/);
  });
});

describe('matching commands', () => {
  const all = entries(createGlobalCommands(deps()));

  it('an empty query shows no commands, but > lists them all', () => {
    expect(matchCommands(all, '', 'all')).toEqual({ strong: [], weak: [], search: undefined });
    expect(matchCommands(all, '', 'commands').strong).toHaveLength(all.length);
  });

  it('a title word starting with the query is a strong match, with highlight ranges', () => {
    const { strong, weak, search } = matchCommands(all, 'sett', 'all');
    expect(strong.map((i) => i.title)).toEqual(['Settings']);
    expect(strong[0]?.highlights).toEqual([[0, 4]]);
    // Search for "sett" is always there, apart from the matches: it goes last.
    expect(weak).toEqual([]);
    expect(search?.title).toBe('Search for "sett"');
  });

  it('a one-character query is never strong', () => {
    expect(matchCommands(all, 's', 'all').strong).toEqual([]);
    expect(matchCommands(all, 's', 'all').weak.length).toBeGreaterThan(1);
  });

  it('keywords match weakly or strongly by the same rule', () => {
    const { strong } = matchCommands(all, 'dark', 'all');
    expect(strong.map((i) => i.title)).toContain('Switch theme…');
  });

  it('a substring inside a word is weak', () => {
    const { strong, weak } = matchCommands(all, 'ttings', 'all');
    expect(strong).toEqual([]);
    expect(weak.map((i) => i.title)).toContain('Settings');
  });

  it('after > the rest of the query filters the commands', () => {
    const q = parseQuery('>theme');
    const { strong } = matchCommands(all, q.text, q.mode);
    expect(strong.map((i) => i.title)).toEqual(['Switch theme…']);
  });

  it('ids are prefixed and carry the command', () => {
    const { strong } = matchCommands(all, 'sett', 'all');
    expect(strong[0]?.id).toBe('cmd:shell.settings');
    expect(strong[0]?.href).toBe('/settings');
    expect(strong[0]?.command?.id).toBe('shell.settings');
  });

  it('a sub-page lists its own commands, filtered by the query', () => {
    const children: Command[] = [
      { id: 'p.maya', title: 'Maya Lind', run: () => undefined },
      { id: 'p.tom', title: 'Tom Becker', run: () => undefined },
    ];
    expect(pageItems(children, 'People', '', ctx).map((i) => i.title)).toEqual([
      'Maya Lind',
      'Tom Becker',
    ]);
    const filtered = pageItems(children, 'People', 'bec', ctx);
    expect(filtered.map((i) => i.title)).toEqual(['Tom Becker']);
    expect(filtered[0]?.highlights).toEqual([[4, 7]]);
  });
});

describe('navigation', () => {
  const services = createFixtureServices({ role: 'admin' });
  const nav = buildNav(
    services.registry,
    {
      ...NAV,
      overrides: { loops: { placement: 'tab', parent: 'threads', order: 20 } },
    },
    { role: 'admin', features: [] },
  );
  const rows = navigationRows(nav);

  it('lists Home, Inbox, every top item and every tab', () => {
    const titles = rows.map((r) => r.title);
    expect(titles.slice(0, 3)).toEqual(['Go to Home', 'Go to Inbox', 'Go to Threads']);
    expect(titles).toContain('Go to Threads');
    expect(titles).toContain('Go to Threads › Loops');
    expect(titles).toContain('Go to Meetings › Action items');
    expect(titles).not.toContain('Go to Loops');
    expect(rows.find((r) => r.title === 'Go to Threads › Loops')?.href).toBe('/loops');
  });

  it('filters by the local rule with highlights', () => {
    const found = filterNavigation(rows, 'loops');
    expect(found.map((r) => r.title)).toEqual(['Go to Threads › Loops']);
    expect(found[0]?.highlights).toEqual([[16, 21]]);
    expect(filterNavigation(rows, '')).toHaveLength(rows.length);
  });

  it('ids are unique even when a tab shares its module path', () => {
    expect(new Set(rows.map((r) => r.id)).size).toBe(rows.length);
  });

  it('a hidden module has no rows', () => {
    const guestNav = buildNav(services.registry, NAV, { role: 'guest', features: [] });
    expect(navigationRows(guestNav).map((r) => r.title)).not.toContain('Go to CRM');
  });
});

describe('entities', () => {
  it('maps the search response to rows in the fixed kind order, at most 5 per group', async () => {
    const services = createFixtureServices({ role: 'member' });
    const response = await searchEntities(
      createMockSearchProvider({ delayMs: 0, user: services.user }),
      'a',
      signal,
    );
    const modules = services.registry.modules.map((m) => ({
      kinds: (m.refs ?? []).map((r) => r.kind),
    }));
    const groups = entityGroups(response, modules);
    expect(groups.map((g) => g.kind)).toEqual(
      [
        'task',
        'meeting',
        'thread',
        'loop',
        'note',
        'experiment',
        'company',
        'person',
        'campaign',
      ].filter((k) => response.groups.some((g) => g.kind === k)),
    );
    for (const g of groups) expect(g.items.length).toBeLessThanOrEqual(5);
    const first = groups[0]?.items[0];
    expect(first?.id).toBe(`ent:${first?.ref ?? ''}`);
    expect(first?.search?.ref).toBe(first?.ref);
    expect(groups[0]?.label).toBe('Tasks');
  });

  it('title highlights come from the server', async () => {
    const response = await searchEntities(
      createMockSearchProvider({ delayMs: 0, user: fixtureUser('member') }),
      'pricing',
      signal,
    );
    const groups = entityGroups(response, []);
    const withRanges = groups.flatMap((g) => g.items).find((i) => i.highlights);
    expect(withRanges?.highlights?.[0]?.[1]).toBeGreaterThan(0);
  });
});

describe('entities and module visibility', () => {
  const hit = (ref: string, kind: string, title: string) => ({
    ref,
    kind,
    title,
    highlights: { title: [], snippet: [] },
    chip: { status: null },
  });
  const answer = {
    groups: [
      { kind: 'company', total_estimate: 1, items: [hit('C-7', 'company', 'Halcyon Pay')] },
      { kind: 'task', total_estimate: 1, items: [hit('T-1', 'task', 'A task')] },
    ],
  };

  it('drops hits whose kind belongs to a module the viewer cannot see', () => {
    const guest = createFixtureServices({ role: 'guest' });
    const kinds = visibleKinds(guest.registry.modules, { role: 'guest', features: [] });
    expect(kinds).not.toContain('company');
    expect(kinds).toContain('task');
    const groups = entityGroups(answer, [{ kinds }], kinds);
    expect(groups.map((g) => g.kind)).toEqual(['task']);
  });

  it('asks the search for the visible kinds only', async () => {
    const search = vi.fn(() => Promise.resolve({ groups: [] }));
    await searchEntities({ search }, 'hal', signal, ['task']);
    expect(search).toHaveBeenCalledWith('hal', expect.objectContaining({ kinds: ['task'] }));
  });
});

describe('exact ref', () => {
  it('recognises refs and canonicalises them', () => {
    expect(exactRefOf('ab-14')).toBe('AB-14');
    expect(exactRefOf('  t-205  ')).toBe('T-205');
    expect(exactRefOf('l-3/RUN-42')).toBe('L-3/run-42');
    expect(exactRefOf('m-41@100s')).toBe('M-41@01:40');
    expect(exactRefOf('stripe:acme:cus_123')).toBe('stripe:acme:cus_123');
    expect(exactRefOf('pricing page')).toBeNull();
    expect(exactRefOf('')).toBeNull();
  });

  it('shows the ref at once while the lookup runs', () => {
    expect(pendingExactRow('AB-14')).toMatchObject({
      id: 'ref:AB-14',
      title: 'AB-14',
      state: 'pending',
    });
  });

  it('renders each resolve state in the words of SHL-FR-21', async () => {
    const member = createMockRefResolver({ user: fixtureUser('member') });
    const guest = createMockRefResolver({ user: fixtureUser('guest') });
    const ok = await resolveExactRow(member, 'T-205', signal);
    expect(ok).toMatchObject({
      title: 'Quality Check: list failing tests in the PR comment',
      state: 'active',
    });
    expect((await resolveExactRow(member, 'C-41', signal)).title).toBe('C-41 · no access');
    expect((await resolveExactRow(member, 'T-12', signal)).title).toBe('T-12 · deleted');
    const gone = await resolveExactRow(guest, 'C-41', signal);
    expect(gone).toMatchObject({ title: 'Not found', state: 'unavailable' });
    expect(JSON.stringify(gone)).not.toContain('C-41'.toLowerCase());
  });

  it('ignores a stale lookup when two complete in reverse order (signal honoured or not)', async () => {
    const answer = (ref: string): ResolvedRef => ({
      ref,
      canonical_ref: ref,
      id: null,
      module: 'tasks',
      entity_type: 'task',
      title: `Title of ${ref}`,
      chip_state: null,
      state: 'active',
      url: null,
    });
    for (const honours of [true, false]) {
      const finish = new Map<string, () => void>();
      const resolver: RefResolver = {
        resolve: (ref, options) =>
          new Promise<ResolvedRef>((resolve, reject) => {
            finish.set(ref, () => {
              resolve(answer(ref));
            });
            if (honours) {
              options?.signal?.addEventListener('abort', () => {
                reject(new DOMException('aborted', 'AbortError'));
              });
            }
          }),
      };
      const runner = createAsyncRunner();
      const shown: string[] = [];
      for (const ref of ['T-1', 'T-2']) {
        runner.run(
          (s) => resolveExactRow(resolver, ref, s),
          (row) => shown.push(row.title),
        );
      }
      finish.get('T-2')?.();
      await new Promise((r) => setTimeout(r, 0));
      finish.get('T-1')?.();
      await new Promise((r) => setTimeout(r, 0));
      expect(shown).toEqual(['Title of T-2']);
    }
  });
});

describe('recent', () => {
  /** A visits source that answers `refs` (the server's order, newest first). */
  const server =
    (refs: readonly string[]): RecentSource =>
    () =>
      Promise.resolve(refs);

  it("shows the server's recents in order, re-resolved, and drops unavailable refs", async () => {
    const user = fixtureUser('member');
    const rows = await loadRecentRows(
      server(['T-12', 'ZZ-9', 'C-41', 'T-205']),
      createMockRefResolver({ user }),
      signal,
    );
    // The server's order; the unavailable ref is left out; the current state, not an old title.
    expect(rows.map((r) => r.title)).toEqual([
      'T-12 · deleted',
      'C-41 · no access',
      'Quality Check: list failing tests in the PR comment',
    ]);
    expect(rows.map((r) => r.id)).toEqual(['recent:T-12', 'recent:C-41', 'recent:T-205']);
  });

  it('reads GET /me/visits?project=all&limit=10, and nothing for a guest', async () => {
    const listVisits = vi.fn<PlatformApi['listVisits']>(() =>
      Promise.resolve({
        items: [
          { ref: 'T-226', visited_at: '2026-12-10T09:05:00Z' },
          { ref: 'T-205', visited_at: '2026-12-10T09:00:00Z' },
        ],
      }),
    );
    const api = createStubApi({ listVisits });
    const member = visitsSource(api, fixtureUser('member'));
    expect(await member(signal)).toEqual(['T-226', 'T-205']);
    expect(listVisits).toHaveBeenCalledWith({ project: 'all', limit: 10, signal });
    listVisits.mockClear();
    expect(await visitsSource(api, fixtureUser('guest'))(signal)).toEqual([]);
    expect(listVisits).not.toHaveBeenCalled();
  });

  it('shows no recents when the list fails', async () => {
    const user = fixtureUser('member');
    const failing: RecentSource = () => Promise.reject(new Error('503'));
    expect(await loadRecentRows(failing, createMockRefResolver({ user }), signal)).toEqual([]);
  });

  it('keeps going when one lookup fails', async () => {
    const user = fixtureUser('member');
    const real = createMockRefResolver({ user });
    const flaky: RefResolver = {
      resolve: (ref, o) =>
        ref === 'T-205' ? Promise.reject(new Error('503')) : real.resolve(ref, o),
    };
    const rows = await loadRecentRows(server(['T-226', 'T-205']), flaky, signal);
    expect(rows.map((r) => r.ref)).toEqual(['T-226']);
  });

  it('leaves out the recent row of the exact ref the query names (no second row with its name)', async () => {
    const user = fixtureUser('member');
    const rows = await loadRecentRows(
      server(['T-226', 'T-205']),
      createMockRefResolver({ user }),
      signal,
    );
    expect(filterRecent(rows, 'T-205', 'T-205')).toEqual([]);
    expect(filterRecent(rows, '', 'T-205').map((r) => r.ref)).toEqual(['T-226']);
    expect(filterRecent(rows, 't-2', null).map((r) => r.ref)).toEqual(['T-226', 'T-205']);
  });

  it('filters by the local rule on title and ref', async () => {
    const user = fixtureUser('member');
    const rows = await loadRecentRows(
      server(['T-226', 'T-205']),
      createMockRefResolver({ user }),
      signal,
    );
    expect(filterRecent(rows, '')).toHaveLength(2);
    expect(filterRecent(rows, 'kestrel').map((r) => r.ref)).toEqual(['T-226']);
    expect(filterRecent(rows, 't-205').map((r) => r.ref)).toEqual(['T-205']);
  });
});

describe('moving the local recents to the server', () => {
  const member = fixtureUser('member');
  const keep = (refs: string[], user = member.id) => {
    localStorage.setItem(RECENT_KEY, JSON.stringify({ user, refs }));
  };

  it('posts the local key once, oldest first, and removes it, even when the server refuses one', async () => {
    keep(['T-226', 'ZZ-9', 'T-205']);
    const record = vi.fn((ref: string) =>
      ref === 'ZZ-9'
        ? Promise.reject(new ApiError({ kind: 'not_found', status: 404, code: 'not_found' }))
        : Promise.resolve(),
    );
    const prefs = createLocalPrefs({ user: member });
    await moveLocalRecents(prefs, record);
    expect(record.mock.calls.map((c) => c[0])).toEqual(['T-205', 'ZZ-9', 'T-226']);
    expect(localStorage.getItem(RECENT_KEY)).toBeNull();
    // A second load posts nothing.
    record.mockClear();
    await moveLocalRecents(createLocalPrefs({ user: member }), record);
    expect(record).not.toHaveBeenCalled();
  });

  it('keeps the key for the next load when the server cannot be reached', async () => {
    keep(['T-226', 'T-205']);
    const record = vi.fn((ref: string) =>
      ref === 'T-226'
        ? Promise.reject(new ApiError({ kind: 'network', status: 0 }))
        : Promise.resolve(),
    );
    await moveLocalRecents(createLocalPrefs({ user: member }), record);
    expect(localStorage.getItem(RECENT_KEY)).not.toBeNull();
    record.mockClear();
    record.mockImplementation(() => Promise.resolve());
    await moveLocalRecents(createLocalPrefs({ user: member }), record);
    expect(record.mock.calls.map((c) => c[0])).toEqual(['T-205', 'T-226']);
    expect(localStorage.getItem(RECENT_KEY)).toBeNull();
  });

  it("posts nothing for a guest or for another user's list, and removes the key", async () => {
    const record = vi.fn(() => Promise.resolve());
    keep(['T-205'], 'u-someone-else');
    await moveLocalRecents(createLocalPrefs({ user: member }), record);
    keep(['T-205'], fixtureUser('guest').id);
    await moveLocalRecents(createLocalPrefs({ user: fixtureUser('guest') }), record);
    expect(record).not.toHaveBeenCalled();
    expect(localStorage.getItem(RECENT_KEY)).toBeNull();
  });
});

describe('composition from real providers', () => {
  it('an empty query shows recent and Go to; a ref query puts the exact row first', async () => {
    const services = createFixtureServices({ role: 'member' });
    const nav = buildNav(services.registry, NAV, { role: 'member', features: [] });
    const recent = await loadRecentRows(() => Promise.resolve(['T-205']), services.refs, signal);
    const empty = composeGroups({
      mode: 'all',
      exact: [],
      recent: filterRecent(recent, ''),
      commands: matchCommands([], '', 'all'),
      entities: [],
      navigation: filterNavigation(navigationRows(nav), ''),
    });
    expect(empty.map((g) => g.id)).toEqual(['recent', 'navigation']);
    const exact = await resolveExactRow(services.refs, 'AB-14', signal);
    const withRef = composeGroups({
      mode: 'all',
      exact: [exact],
      recent: [],
      commands: matchCommands([], 'AB-14', 'all'),
      entities: [],
      navigation: [],
    });
    expect(withRef[0]?.id).toBe('exact');
  });
});
