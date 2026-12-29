import { describe, expect, it, vi } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import type { RefResolver, ResolvedRef } from './types';
import { followRef } from './follow';

const ORIGIN = 'https://wrapt.example';

function run(
  splat: string,
  options: {
    role?: 'admin' | 'member' | 'guest';
    t?: number;
    hash?: string;
    features?: string[];
    refs?: RefResolver;
    signal?: AbortSignal;
  } = {},
) {
  const services = createFixtureServices({
    role: options.role ?? 'admin',
    features: options.features ?? [],
  });
  const refs = options.refs ?? services.refs;
  return followRef({
    input: { splat, t: options.t, hash: options.hash },
    shell: { ...services, refs },
    origin: ORIGIN,
    ...(options.signal ? { signal: options.signal } : {}),
  });
}

describe('followRef: known prefixes never reach the resolver', () => {
  it('redirects T-205 to the module route without a network call', async () => {
    const resolve = vi.fn();
    const out = await run('T-205', { refs: { resolve } });
    expect(out).toMatchObject({ kind: 'redirect', to: '/tasks/$ref', params: { ref: 'T-205' } });
    expect(resolve).not.toHaveBeenCalled();
  });
});

describe('followRef: a person or an organization always asks the resolver', () => {
  it('follows the panel address the server names, also with projects off', async () => {
    const resolve = vi.fn((ref: string) =>
      Promise.resolve(entity(ref, { module: 'directory', url: `/?peek=${ref}` })),
    );
    const out = await run('P-214', { refs: { resolve } });
    expect(resolve).toHaveBeenCalledTimes(1);
    expect(out).toEqual({
      kind: 'redirect',
      to: '/',
      search: { peek: 'P-214' },
      hash: undefined,
    });
  });

  it('opens the page of the CRM where the server names it', async () => {
    const refs: RefResolver = {
      resolve: (ref) => Promise.resolve(entity(ref, { url: `/crm/companies/${ref}` })),
    };
    expect(await run('C-12', { refs })).toMatchObject({
      kind: 'redirect',
      to: '/crm/companies/C-12',
      search: {},
    });
  });

  it('shows the state of a contact that is gone instead of a page of the CRM', async () => {
    const refs: RefResolver = {
      resolve: (ref) => Promise.resolve(entity(ref, { state: 'deleted', title: null })),
    };
    expect(await run('P-214', { refs })).toMatchObject({
      kind: 'state',
      resolved: { state: 'deleted' },
    });
  });
});

describe('followRef: states', () => {
  it('shows restricted for a member behind a disabled feature (no title)', async () => {
    const services = createFixtureServices({ role: 'member', features: [] });
    // CRM visible by role but flagged off in this registry: use the flagged fixture set.
    const { fixtureModulesCrmFlagged } = await import('@/test/fixtures/modules');
    const flagged = createFixtureServices({ role: 'member', modules: fixtureModulesCrmFlagged });
    const out = await followRef({
      input: { splat: 'C-41' },
      shell: flagged,
      origin: ORIGIN,
    });
    expect(services.user.role).toBe('member');
    expect(out).toMatchObject({ kind: 'state', resolved: { state: 'restricted', title: null } });
  });

  it('shows "not found" for a guest on a gated module, same as a nonexistent key', async () => {
    const a = await run('C-41', { role: 'guest' });
    const b = await run('C-99999', { role: 'guest' });
    expect(a).toMatchObject({ kind: 'state', resolved: { state: 'unavailable' } });
    expect(b).toMatchObject({ kind: 'state', resolved: { state: 'unavailable' } });
  });

  it('shows deleted, with restore when the response allows it', async () => {
    const refs: RefResolver = {
      resolve: (ref) =>
        Promise.resolve(entity(ref, { state: 'deleted', title: null, can_restore: true })),
    };
    expect(await run('ZZ-12', { refs })).toMatchObject({
      kind: 'state',
      resolved: { state: 'deleted', can_restore: true },
    });
  });

  it('answers an invalid ref with the not-found state', async () => {
    expect(await run('%%%')).toMatchObject({ kind: 'state', resolved: { state: 'unavailable' } });
    expect(await run('nope')).toMatchObject({ kind: 'state', resolved: { state: 'unavailable' } });
  });

  it('lets a resolver error propagate (the route shows Retry)', async () => {
    const refs: RefResolver = { resolve: () => Promise.reject(new Error('boom')) };
    await expect(run('ZZ-1', { refs })).rejects.toThrow('boom');
  });
});

describe('followRef: anchors survive every redirect', () => {
  it('carries t from an aliased ref into the survivor', async () => {
    const out = await run('OLD-41@12:34');
    expect(out).toMatchObject({
      kind: 'redirect',
      to: '/meetings/$ref',
      params: { ref: 'M-41' },
      search: { t: 754 },
    });
  });

  it('carries ?t= and the URL hash through an alias', async () => {
    const out = await run('OLD-41', { t: 90, hash: 'u-311' });
    expect(out).toMatchObject({ kind: 'redirect', search: { t: 90 }, hash: 'u-311' });
  });

  it('carries the incoming t and hash into a followed resolver url', async () => {
    const refs: RefResolver = {
      resolve: (ref) =>
        Promise.resolve(entity(ref, { state: 'active', url: '/revenue/customers/cus_123?tab=a' })),
    };
    const out = await run('ZZ-1', { refs, t: 12, hash: 'u-1' });
    expect(out).toEqual({
      kind: 'redirect',
      to: '/revenue/customers/cus_123',
      search: { tab: 'a', t: 12 },
      hash: 'u-1',
    });
  });

  it('keeps the requested fragment over the one in the resolver url', async () => {
    const refs: RefResolver = {
      resolve: (ref) =>
        Promise.resolve(entity(ref, { state: 'active', url: '/notes/N-1#default' })),
    };
    expect(await run('ZZ-1#chosen', { refs })).toMatchObject({ to: '/notes/N-1', hash: 'chosen' });
    expect(await run('ZZ-1', { refs, hash: 'chosen' })).toMatchObject({ hash: 'chosen' });
    expect(await run('ZZ-1', { refs })).toMatchObject({ hash: 'default' });
    // The router reports a URL without a fragment as ''; that is no fragment at all.
    expect(await run('ZZ-1', { refs, hash: '' })).toMatchObject({ hash: 'default' });
  });

  it('follows the external ref through the resolver with its url', async () => {
    const out = await run('stripe:acme:cus_123');
    expect(out).toMatchObject({ kind: 'redirect', to: '/revenue/customers/cus_123' });
  });

  it('lets the survivor ref carry its own anchor over the incoming one', async () => {
    const refs: RefResolver = {
      resolve: (ref) =>
        Promise.resolve(entity(ref, { state: 'merged', canonical_ref: 'M-41@00:05' })),
    };
    const out = await run('ZZ-1', { refs, t: 90 });
    expect(out).toMatchObject({ kind: 'redirect', to: '/meetings/$ref', search: { t: 5 } });
  });
});

describe('followRef: merge cap and cycles', () => {
  it('follows a merge into a known prefix and into another unknown one', async () => {
    const merges: Record<string, string> = { 'ZZ-12': 'M-7', 'YY-1': 'XX-2' };
    const refs: RefResolver = {
      resolve: (ref) =>
        Promise.resolve(
          merges[ref]
            ? entity(ref, { state: 'merged', canonical_ref: merges[ref], title: null })
            : entity(ref, { state: 'active', url: '/revenue/customers/cus_9' }),
        ),
    };
    expect(await run('ZZ-12', { refs })).toMatchObject({
      kind: 'redirect',
      to: '/meetings/$ref',
      params: { ref: 'M-7' },
    });
    expect(await run('YY-1', { refs })).toMatchObject({
      kind: 'redirect',
      to: '/revenue/customers/cus_9',
    });
  });

  it('ends a merge cycle in "not found" after two hops', async () => {
    const resolve = vi.fn((ref: string) =>
      Promise.resolve(
        entity(ref, { state: 'merged', canonical_ref: ref === 'ZZ-90' ? 'ZZ-91' : 'ZZ-90' }),
      ),
    );
    const out = await run('ZZ-90', { refs: { resolve } });
    expect(out).toMatchObject({ kind: 'state', resolved: { state: 'unavailable', title: null } });
    expect(resolve.mock.calls.length).toBeLessThanOrEqual(3);
  });

  it('does not follow a chain longer than two hops', async () => {
    const chain: Record<string, string> = { 'ZZ-1': 'ZZ-2', 'ZZ-2': 'ZZ-3', 'ZZ-3': 'ZZ-4' };
    const resolve = vi.fn((ref: string) =>
      Promise.resolve(
        chain[ref]
          ? entity(ref, { state: 'merged', canonical_ref: chain[ref] })
          : entity(ref, { state: 'active', url: '/tasks/T-1' }),
      ),
    );
    const out = await run('ZZ-1', { refs: { resolve } });
    expect(out).toMatchObject({ kind: 'state', resolved: { state: 'unavailable' } });
    expect(resolve).toHaveBeenCalledTimes(3);
  });

  it('ends the mock C-90/C-91 cycle in "not found" for a prefix the viewer cannot see', async () => {
    const out = await run('C-90', { role: 'guest' });
    expect(out).toMatchObject({ kind: 'state', resolved: { state: 'unavailable' } });
  });
});

describe('followRef: the url guard', () => {
  it.each([
    ['https://evil.example/x'],
    ['//evil.example/x'],
    ['javascript:alert(1)'],
    ['/r/T-303'],
    ['/R/T-304'],
    ['/R'],
    ['/%52/T-1'],
    ['/r'],
    ['/%72/T-1'],
    ['/R/../r/T-1'],
    ['data:text/html,x'],
    ['http://wrapt.example/tasks/T-1'],
  ])('does not follow %s and shows the state with its title', async (url) => {
    const refs: RefResolver = {
      resolve: (ref) => Promise.resolve(entity(ref, { state: 'active', url, title: 'A task' })),
    };
    const out = await run('ZZ-300', { refs });
    expect(out).toMatchObject({ kind: 'state', resolved: { state: 'active', title: 'A task' } });
  });

  it('shows the state of the mock guard cases T-300..T-303 when T is unknown to the registry', async () => {
    const services = createFixtureServices({ role: 'admin' });
    const { createModuleRegistry } = await import('../registry');
    const { fixtureModules } = await import('@/test/fixtures/modules');
    const noTasks = createModuleRegistry(fixtureModules.filter((m) => m.id !== 'tasks'));
    for (const ref of ['T-300', 'T-301', 'T-302', 'T-303', 'T-304']) {
      const out = await followRef({
        input: { splat: ref },
        shell: { ...services, registry: noTasks },
        origin: ORIGIN,
      });
      expect(out).toMatchObject({ kind: 'state', resolved: { state: 'active' } });
    }
  });

  it('follows a same-origin absolute url and a url without a url (state)', async () => {
    const same: RefResolver = {
      resolve: (ref) =>
        Promise.resolve(entity(ref, { state: 'archived', url: `${ORIGIN}/notes/N-1#b7` })),
    };
    expect(await run('ZZ-2', { refs: same })).toMatchObject({
      kind: 'redirect',
      to: '/notes/N-1',
      hash: 'b7',
    });
    const none: RefResolver = {
      resolve: (ref) => Promise.resolve(entity(ref, { state: 'active', url: null })),
    };
    expect(await run('ZZ-2', { refs: none })).toMatchObject({ kind: 'state' });
  });
});

describe('followRef: abort', () => {
  it('passes the signal to the resolver', async () => {
    const seen: (AbortSignal | undefined)[] = [];
    const refs: RefResolver = {
      resolve: (ref, o) => {
        seen.push(o?.signal);
        return Promise.resolve(entity(ref, { state: 'unavailable' }));
      },
    };
    const c = new AbortController();
    await run('ZZ-1', { refs, signal: c.signal });
    expect(seen[0]).toBe(c.signal);
  });
});

function entity(ref: string, over: Partial<ResolvedRef>): ResolvedRef {
  return {
    ref,
    canonical_ref: ref,
    id: ref,
    module: 'tasks',
    entity_type: 'task',
    title: 'Title',
    chip_state: null,
    state: 'active',
    url: null,
    ...over,
  };
}

describe('followRef: projects (PJ2 D2)', () => {
  const halcyon = { id: '019a0000-0000-7000-8000-000000000002', slug: 'halcyon', name: 'Halcyon' };

  function runIn(
    splat: string,
    refs: RefResolver,
    projects: { enabled: boolean; slugs: readonly string[] },
    over: { t?: number; hash?: string; currentProject?: string } = {},
  ) {
    const services = createFixtureServices({ role: 'admin', features: [] });
    return followRef({
      input: { splat, t: over.t, hash: over.hash },
      shell: { ...services, refs },
      origin: ORIGIN,
      projects,
      ...(over.currentProject === undefined ? {} : { currentProject: over.currentProject }),
    });
  }

  it('with projects on, asks the resolver even for a known prefix and goes to the ref project', async () => {
    const resolve = vi.fn((ref: string) =>
      Promise.resolve(
        entity(ref, { url: '/tasks/T-205', project: halcyon, title: 'Pricing review' }),
      ),
    );
    const out = await runIn(
      'T-205',
      { resolve },
      { enabled: true, slugs: ['default', 'halcyon'] },
      { t: 5, hash: 'c1' },
    );
    expect(resolve).toHaveBeenCalledTimes(1);
    expect(out).toEqual({
      kind: 'redirect',
      to: '/tasks/T-205',
      search: { t: 5 },
      hash: 'c1',
      project: 'halcyon',
    });
  });

  it('with projects on, a known prefix without a project in the answer keeps the module redirect', async () => {
    const resolve = vi.fn((ref: string) => Promise.resolve(entity(ref, { url: '/tasks/T-205' })));
    const out = await runIn('T-205', { resolve }, { enabled: true, slugs: ['default'] });
    expect(out).toMatchObject({ kind: 'redirect', to: '/tasks/$ref', params: { ref: 'T-205' } });
  });

  it('with projects on, a project the person cannot see is no access, with no title', async () => {
    const resolve = vi.fn((ref: string) =>
      Promise.resolve(entity(ref, { state: 'restricted', title: null, project: halcyon })),
    );
    const out = await runIn('T-205', { resolve }, { enabled: true, slugs: ['default'] });
    expect(out).toEqual({ kind: 'no_access', projectName: 'Halcyon' });
  });

  it('with projects on, a readable ref in a project outside the bootstrap goes to the guard', async () => {
    const resolve = vi.fn((ref: string) =>
      Promise.resolve(entity(ref, { state: 'archived', url: '/tasks/T-9', project: halcyon })),
    );
    const out = await runIn('T-9', { resolve }, { enabled: true, slugs: ['default'] });
    expect(out).toMatchObject({ kind: 'redirect', to: '/tasks/T-9', project: 'halcyon' });
  });

  it('with projects off, nothing changes: the project field is ignored and prefixes never call', async () => {
    const resolve = vi.fn((ref: string) =>
      Promise.resolve(entity(ref, { url: '/tasks/T-205', project: halcyon })),
    );
    const out = await runIn('T-205', { resolve }, { enabled: false, slugs: [] });
    expect(out).toMatchObject({ kind: 'redirect', to: '/tasks/$ref' });
    expect(resolve).not.toHaveBeenCalled();
    const other = await runIn('ZZ-12', { resolve }, { enabled: false, slugs: [] });
    expect(other).toMatchObject({ kind: 'redirect', to: '/tasks/T-205' });
    expect(other).not.toHaveProperty('project');
  });

  describe('a meeting shared with the current project (PJ4S)', () => {
    const fernhill = {
      id: '019a0000-0000-7000-8000-000000000003',
      slug: 'fernhill',
      name: 'Fernhill',
    };
    const shared = (ref: string) =>
      Promise.resolve(
        entity(ref, {
          module: 'meetings',
          url: '/meetings/M-41',
          project: halcyon,
          shared_projects: [fernhill],
        }),
      );
    const on = { enabled: true, slugs: ['default', 'halcyon', 'fernhill'] };

    it('goes to the current project when it is one the meeting is shared with', async () => {
      const out = await runIn('M-41', { resolve: shared }, on, { currentProject: 'fernhill' });
      expect(out).toMatchObject({ kind: 'redirect', to: '/meetings/M-41', project: 'fernhill' });
    });

    it('keeps the home project from another project and when there is no current one', async () => {
      const other = await runIn('M-41', { resolve: shared }, on, { currentProject: 'default' });
      expect(other).toMatchObject({ kind: 'redirect', project: 'halcyon' });
      const none = await runIn('M-41', { resolve: shared }, on);
      expect(none).toMatchObject({ kind: 'redirect', project: 'halcyon' });
    });

    it('ignores a shared project the person is not a member of', async () => {
      const out = await runIn(
        'M-41',
        { resolve: shared },
        { enabled: true, slugs: ['default', 'halcyon'] },
        { currentProject: 'fernhill' },
      );
      expect(out).toMatchObject({ kind: 'redirect', project: 'halcyon' });
    });

    it('is ignored while projects are off', async () => {
      const off = { enabled: false, slugs: [] };
      const out = await runIn('M-41', { resolve: shared }, off, { currentProject: 'fernhill' });
      expect(out).not.toHaveProperty('project');
    });
  });
});
