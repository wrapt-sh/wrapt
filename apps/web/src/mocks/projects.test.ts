import { describe, expect, it } from 'vitest';
import { MOCK_USERS } from './fixtures';
import {
  mockProjectsBootstrap,
  resetMockProjects,
  seedMockupProjects,
  setIsolation,
  setMockCurrencyGuards,
} from './projects';
import { endMockSession, startMockSession } from './state';
import { gwen, maya, mockServer, request, tom } from './test-helpers';

mockServer(() => {
  resetMockProjects();
});

const ines = MOCK_USERS[3]?.user.id ?? '';
const priya = MOCK_USERS[7]?.user.id ?? '';

interface Project {
  id: string;
  slug: string;
  name: string;
  currency: string;
  status: string;
  version: number;
  description: string;
}
interface Entry {
  project: Project;
  role: string | null;
  modules_off: string[];
}
interface Problem {
  code: string;
  module_code?: string;
  errors?: { pointer?: string; code: string }[];
  current_version?: number;
  modules?: string[];
  module?: string;
}
const json = async <T>(res: Response) => (await res.json()) as T;
const problemOf = (res: Response) => json<Problem>(res);
const post = (path: string, body?: unknown) => request(path, 'POST', body ?? undefined);
const patch = (path: string, body: unknown, version?: number) =>
  request(path, 'PATCH', body, version === undefined ? {} : { 'If-Match': `"${String(version)}"` });
const list = async (scope = '') =>
  (await json<{ items: Entry[] }>(await request(`projects${scope}`))).items;
const bootstrapOf = async () =>
  json<{ isolation: boolean; projects: { slug: string; role: string; modules: unknown[] }[] }>(
    await request('bootstrap'),
  );

describe('the default state', () => {
  it('is isolation off with the one Default project, as before', async () => {
    const boot = await bootstrapOf();
    expect(boot.isolation).toBe(false);
    expect(boot.projects).toEqual([
      {
        id: '019a0000-0000-7000-8000-000000000001',
        slug: 'default',
        name: 'Default',
        role: 'admin',
        modules: [],
        currency: 'USD',
      },
    ]);
  });

  it('gives a member the Default project as a member', async () => {
    startMockSession(tom);
    const boot = await bootstrapOf();
    expect(boot.projects.map((p) => [p.slug, p.role])).toEqual([['default', 'member']]);
  });

  it('lists the Default project', async () => {
    const items = await list();
    expect(items.map((e) => e.project.slug)).toEqual(['default']);
    // Isolation off: every person is in the first project; the default caller is a workspace admin,
    // who is Default's project admin in the mock (the same role the bootstrap reports).
    expect(items[0]?.role).toBe('admin');
  });
});

describe('the mockup projects', () => {
  it('seeds Default, Halcyon, Fernhill and the archived Orchard, isolation on', async () => {
    seedMockupProjects();
    const boot = await bootstrapOf();
    expect(boot.isolation).toBe(true);
    // A workspace admin sees every active project; Orchard is archived.
    expect(boot.projects.map((p) => p.slug)).toEqual(['default', 'halcyon', 'fernhill']);
    expect(boot.projects.every((p) => p.role === 'admin')).toBe(true);
    const halcyon = boot.projects.find((p) => p.slug === 'halcyon');
    const off = (halcyon?.modules as { id: string; enabled: boolean }[])
      .filter((m) => !m.enabled)
      .map((m) => m.id);
    expect([...off].sort()).toEqual(['ab', 'boards', 'campaigns', 'loops', 'meetings', 'revenue']);
  });

  it('shows a member only the active projects they belong to, with their role', () => {
    seedMockupProjects();
    startMockSession(ines);
    const boot = mockProjectsBootstrap(ines, 'member');
    expect(boot.projects.map((p) => [p.slug, p.role])).toEqual([
      ['default', 'member'],
      ['fernhill', 'member'],
    ]);
  });

  it('lists a null role for a workspace admin who is not a member of the project', async () => {
    seedMockupProjects();
    const all = await list('?scope=all');
    const roles = Object.fromEntries(all.map((e) => [e.project.slug, e.role]));
    expect(roles).toEqual({
      default: 'admin',
      halcyon: 'member',
      fernhill: null,
      orchard: 'admin',
    });
  });

  it('scope=all adds the archived project for a workspace admin only', async () => {
    seedMockupProjects();
    const all = await list('?scope=all');
    expect(all.map((e) => e.project.slug)).toEqual(['default', 'halcyon', 'fernhill', 'orchard']);
    expect(all[3]?.project.status).toBe('archived');
    startMockSession(tom);
    expect((await request('projects?scope=all')).status).toBe(403);
    expect((await request('projects?scope=bogus')).status).toBe(422);
  });
});

describe('reading a project', () => {
  it('gets by slug, id and an old slug, with an ETag', async () => {
    seedMockupProjects();
    const res = await request('projects/halcyon');
    expect(res.headers.get('ETag')).toBe('"1"');
    const halcyon = await json<Project>(res);
    expect((await json<Project>(await request(`projects/${halcyon.id}`))).slug).toBe('halcyon');
    await patch('projects/halcyon', { slug: 'halcyon-co' }, 1);
    const renamed = await json<Project>(await request('projects/halcyon'));
    expect(renamed.slug).toBe('halcyon-co');
  });

  it('answers 404 to a person who is not a member, members list included', async () => {
    seedMockupProjects();
    startMockSession(ines);
    expect((await request('projects/halcyon')).status).toBe(404);
    expect((await request('projects/halcyon/members')).status).toBe(404);
    expect((await request('projects/halcyon/modules')).status).toBe(404);
    expect((await request('projects/halcyon/resources')).status).toBe(404);
    expect((await request('projects/fernhill')).status).toBe(200);
  });

  it('answers 404 for an unknown project and 401 without a session', async () => {
    expect((await request('projects/nope')).status).toBe(404);
    endMockSession();
    expect((await request('projects/default')).status).toBe(401);
  });
});

describe('creating a project', () => {
  it('needs a workspace admin', async () => {
    seedMockupProjects();
    startMockSession(tom);
    expect((await post('projects', { name: 'Zed', slug: 'zed' })).status).toBe(403);
  });

  it('creates one with the caller as admin and a Location', async () => {
    seedMockupProjects();
    const res = await post('projects', { name: ' Zed ', slug: 'zed', currency: 'EUR' });
    expect(res.status).toBe(201);
    expect(res.headers.get('Location')).toBe('/api/v1/projects/zed');
    const created = await json<Project>(res);
    expect(created).toMatchObject({ name: 'Zed', currency: 'EUR', status: 'active', version: 1 });
    const members = await json<{ items: { user_id: string; role: string }[] }>(
      await request('projects/zed/members'),
    );
    expect(members.items).toEqual([expect.objectContaining({ user_id: maya, role: 'admin' })]);
  });

  it.each([
    ['a bad shape', 'Zed', '1zed', 'invalid_slug'],
    ['a short slug', 'Zed', 'z', 'invalid_slug'],
    ['a reserved word', 'Zed', 'tasks', 'reserved_slug'],
    ['another reserved word', 'Zed', 'inbox', 'reserved_slug'],
  ])('refuses %s', async (_name, name, slug, code) => {
    seedMockupProjects();
    const res = await post('projects', { name, slug });
    expect(res.status).toBe(422);
    const errors = (await problemOf(res)).errors ?? [];
    expect(errors.map((e) => ({ pointer: e.pointer, code: e.code }))).toEqual([
      { pointer: '/slug', code },
    ]);
  });

  it('refuses a taken slug (also an old one) and a taken name ignoring case', async () => {
    seedMockupProjects();
    const slug = await post('projects', { name: 'Other', slug: 'halcyon' });
    expect(slug.status).toBe(409);
    expect((await problemOf(slug)).module_code).toBe('projects.taken');
    const name = await post('projects', { name: 'HALCYON', slug: 'other' });
    expect(name.status).toBe(409);
    await patch('projects/fernhill', { slug: 'fernhill-2' }, 1);
    expect((await post('projects', { name: 'Other', slug: 'fernhill' })).status).toBe(409);
  });

  it('refuses a bad name and a bad currency', async () => {
    seedMockupProjects();
    expect((await post('projects', { name: '  ', slug: 'zed' })).status).toBe(422);
    const res = await post('projects', { name: 'Zed', slug: 'zed', currency: 'eur' });
    expect((await problemOf(res)).errors?.[0]?.pointer).toBe('/currency');
  });

  it('answers 409 projects.isolation_off for a second project while isolation is off', async () => {
    const res = await post('projects', { name: 'Zed', slug: 'zed' });
    expect(res.status).toBe(409);
    expect((await problemOf(res)).code).toBe('projects.isolation_off');
    setIsolation(true);
    expect((await post('projects', { name: 'Zed', slug: 'zed' })).status).toBe(201);
  });

  it(':activateIsolation turns it on, once', async () => {
    const first = await json<{ activated_now: boolean; isolation_on: boolean }>(
      await post('projects:activateIsolation'),
    );
    expect(first).toEqual({ activated_now: true, isolation_on: true });
    expect((await bootstrapOf()).isolation).toBe(true);
    const again = await json<{ activated_now: boolean }>(await post('projects:activateIsolation'));
    expect(again.activated_now).toBe(false);
  });
});

describe('editing a project', () => {
  it('patches name and description with If-Match and bumps the version', async () => {
    seedMockupProjects();
    const res = await patch('projects/fernhill', { name: 'Fernhill 2', description: 'New' }, 1);
    expect(res.status).toBe(200);
    expect(res.headers.get('ETag')).toBe('"2"');
    expect(await json<Project>(res)).toMatchObject({
      name: 'Fernhill 2',
      description: 'New',
      version: 2,
    });
  });

  it('answers 412 with the current version to a stale tag and 428 without one', async () => {
    seedMockupProjects();
    await patch('projects/fernhill', { description: 'a' }, 1);
    const stale = await patch('projects/fernhill', { description: 'b' }, 1);
    expect(stale.status).toBe(412);
    expect((await problemOf(stale)).current_version).toBe(2);
    expect((await patch('projects/fernhill', { description: 'b' })).status).toBe(428);
  });

  it('lets a project admin edit and refuses a plain member', async () => {
    seedMockupProjects();
    startMockSession(tom);
    expect((await patch('projects/fernhill', { description: 'by admin' }, 1)).status).toBe(200);
    startMockSession(ines);
    expect((await patch('projects/fernhill', { description: 'by member' }, 2)).status).toBe(403);
  });

  it('refuses a write to an archived project', async () => {
    seedMockupProjects();
    const res = await patch('projects/orchard', { description: 'x' }, 1);
    expect(res.status).toBe(409);
    expect((await problemOf(res)).code).toBe('project.archived');
  });

  it('archives and restores for a workspace admin, bumping the version', async () => {
    seedMockupProjects();
    const archived = await json<Project>(await post('projects/fernhill:archive'));
    expect(archived).toMatchObject({ status: 'archived', version: 2 });
    expect((await bootstrapOf()).projects.map((p) => p.slug)).toEqual(['default', 'halcyon']);
    const restored = await json<Project>(await post('projects/fernhill:restore'));
    expect(restored.status).toBe('active');
    startMockSession(tom);
    expect((await post('projects/fernhill:archive')).status).toBe(403);
  });

  it('refuses archiving while isolation is off', async () => {
    const res = await post('projects/default:archive');
    expect((await problemOf(res)).code).toBe('projects.isolation_off');
  });
});

describe('the currency', () => {
  it('changes when no module holds amounts', async () => {
    seedMockupProjects();
    const res = await post('projects/fernhill:changeCurrency', { currency: 'EUR' });
    expect(await json<Project>(res)).toMatchObject({ currency: 'EUR', version: 2 });
  });

  it('answers project.currency_has_amounts until the relabel is acknowledged', async () => {
    seedMockupProjects();
    const refused = await post('projects/halcyon:changeCurrency', { currency: 'USD' });
    expect(refused.status).toBe(409);
    expect(await problemOf(refused)).toMatchObject({
      code: 'project.currency_has_amounts',
      module: 'crm',
    });
    const ok = await post('projects/halcyon:changeCurrency', {
      currency: 'USD',
      acknowledge_relabel: true,
    });
    expect((await json<Project>(ok)).currency).toBe('USD');
  });

  it('answers projects.currency_guards_missing, which no acknowledgement clears', async () => {
    seedMockupProjects();
    setMockCurrencyGuards('missing');
    const res = await post('projects/halcyon:changeCurrency', {
      currency: 'USD',
      acknowledge_relabel: true,
    });
    expect(res.status).toBe(409);
    expect(await problemOf(res)).toMatchObject({
      code: 'projects.currency_guards_missing',
      modules: ['campaigns', 'crm'],
    });
  });

  it('refuses a bad currency', async () => {
    seedMockupProjects();
    expect((await post('projects/halcyon:changeCurrency', { currency: 'euro' })).status).toBe(422);
  });
});

describe('members', () => {
  it('adds, changes the role of and removes a member', async () => {
    seedMockupProjects();
    const added = await post('projects/fernhill/members', { user_id: priya });
    expect(added.status).toBe(201);
    expect(await json<{ role: string }>(added)).toMatchObject({ role: 'member' });
    const up = await patch('projects/fernhill/members/' + priya, { role: 'admin' });
    expect((await json<{ role: string }>(up)).role).toBe('admin');
    expect((await request('projects/fernhill/members/' + priya, 'DELETE')).status).toBe(204);
  });

  it('refuses a person twice and an unknown person', async () => {
    seedMockupProjects();
    const twice = await post('projects/fernhill/members', { user_id: ines });
    expect((await problemOf(twice)).module_code).toBe('projects.already_member');
    expect((await post('projects/fernhill/members', { user_id: 'nobody' })).status).toBe(422);
  });

  it('keeps the last admin', async () => {
    seedMockupProjects();
    const demote = await patch('projects/fernhill/members/' + tom, { role: 'member' });
    expect(demote.status).toBe(409);
    expect((await problemOf(demote)).module_code).toBe('projects.last_admin');
    const remove = await request('projects/fernhill/members/' + tom, 'DELETE');
    expect((await problemOf(remove)).module_code).toBe('projects.last_admin');
  });

  it('refuses member changes beyond Default while isolation is off', async () => {
    seedMockupProjects();
    setIsolation(false);
    const other = await post('projects/fernhill/members', { user_id: priya });
    expect((await problemOf(other)).code).toBe('projects.isolation_off');
    // The first project still takes member changes (gwen is not in the seeded Default).
    expect((await post('projects/default/members', { user_id: gwen })).status).toBe(201);
  });
});

describe('modules', () => {
  it('lists every switchable module, on unless switched off', async () => {
    seedMockupProjects();
    const { items } = await json<{ items: { module: string; enabled: boolean }[] }>(
      await request('projects/halcyon/modules'),
    );
    expect(items).toHaveLength(12);
    expect(items.find((m) => m.module === 'meetings')?.enabled).toBe(false);
    expect(items.find((m) => m.module === 'tasks')?.enabled).toBe(true);
  });

  it('switches a module off and on, and the bootstrap follows', async () => {
    seedMockupProjects();
    const off = await post('projects/halcyon/modules/tasks:disable');
    expect(await json<{ module: string; enabled: boolean }>(off)).toMatchObject({
      module: 'tasks',
      enabled: false,
    });
    const entry = (await list()).find((e) => e.project.slug === 'halcyon');
    expect(entry?.modules_off).toContain('tasks');
    const on = await post('projects/halcyon/modules/tasks:enable');
    expect((await json<{ enabled: boolean }>(on)).enabled).toBe(true);
  });

  it('refuses an unknown module, a plain member and isolation off', async () => {
    seedMockupProjects();
    expect((await post('projects/halcyon/modules/shell:disable')).status).toBe(422);
    startMockSession(ines);
    expect((await post('projects/fernhill/modules/tasks:disable')).status).toBe(403);
    startMockSession(maya);
    setIsolation(false);
    const res = await post('projects/halcyon/modules/tasks:disable');
    expect((await problemOf(res)).code).toBe('projects.isolation_off');
  });
});

describe('resources', () => {
  it('lists the repos with their base branch and filters by kind', async () => {
    seedMockupProjects();
    const repos = await json<{ items: { kind: string; external_id: string; config: object }[] }>(
      await request('projects/halcyon/resources?kind=github_repo'),
    );
    expect(repos.items).toEqual([
      expect.objectContaining({ external_id: 'acme/halcyon', config: { base_branch: 'main' } }),
    ]);
    const all = await json<{ items: unknown[] }>(await request('projects/halcyon/resources'));
    expect(all.items).toHaveLength(2);
  });

  it('binds, edits the base branch with If-Match, and unbinds', async () => {
    seedMockupProjects();
    const bound = await post('projects/fernhill/resources', {
      kind: 'github_repo',
      external_id: 'acme/fern',
    });
    expect(bound.status).toBe(201);
    const binding = await json<{ id: string; version: number; config: { base_branch: string } }>(
      bound,
    );
    expect(binding.config.base_branch).toBe('main');
    const edited = await patch(
      `projects/fernhill/resources/${binding.id}`,
      { config: { base_branch: 'develop' } },
      1,
    );
    expect(await json<{ version: number; config: object }>(edited)).toMatchObject({
      version: 2,
      config: { base_branch: 'develop' },
    });
    const stale = await patch(
      `projects/fernhill/resources/${binding.id}`,
      { config: { base_branch: 'x' } },
      1,
    );
    expect(stale.status).toBe(412);
    expect((await request(`projects/fernhill/resources/${binding.id}`, 'DELETE')).status).toBe(204);
    expect((await request(`projects/fernhill/resources/${binding.id}`, 'DELETE')).status).toBe(404);
  });

  it('refuses a bad repo, a duplicate and any other editable field', async () => {
    seedMockupProjects();
    expect(
      (await post('projects/fernhill/resources', { kind: 'github_repo', external_id: 'nope' }))
        .status,
    ).toBe(422);
    const dup = await post('projects/halcyon/resources', {
      kind: 'github_repo',
      external_id: 'acme/halcyon',
    });
    expect((await problemOf(dup)).module_code).toBe('projects.resource_exists');
    const id = (
      await json<{ items: { id: string }[] }>(await request('projects/halcyon/resources'))
    ).items[0]?.id;
    const other = await patch(
      `projects/halcyon/resources/${id ?? ''}`,
      { config: { base_branch: 'main', extra: 1 } },
      1,
    );
    expect(other.status).toBe(422);
  });

  it('keeps a Stripe account in one project', async () => {
    seedMockupProjects();
    const res = await post('projects/halcyon/resources', {
      kind: 'stripe_account',
      external_id: 'acct_default_live',
    });
    expect(res.status).toBe(409);
    expect((await problemOf(res)).module_code).toBe('project.resource_in_use');
    const ok = await post('projects/halcyon/resources', {
      kind: 'stripe_account',
      external_id: 'acct_halcyon',
    });
    expect(ok.status).toBe(201);
  });
});
