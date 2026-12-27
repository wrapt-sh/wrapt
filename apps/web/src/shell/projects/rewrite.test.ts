import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { mockBootstrap } from '@/shell/mocks/user';
import {
  createProjectsRewrite,
  firstSegment,
  isProjectSegment,
  RESERVED_SEGMENTS,
  slugOfPublicPath,
} from './rewrite';
import {
  getProjectsState,
  initProjects,
  resetProjects,
  setCommittedSlug,
  type ProjectsState,
} from './store';

const MODULES = ['/tasks', '/crm', '/threads', '/notes'];
const rewrite = createProjectsRewrite({ moduleBasePaths: MODULES });
const URL_BASE = 'http://app.example';
const input = (href: string) => rewrite.input({ url: new URL(href, URL_BASE) });
const output = (href: string) => rewrite.output({ url: new URL(href, URL_BASE) });
const path = (url: URL | undefined) =>
  url ? `${url.pathname}${url.search}${url.hash}` : undefined;

function enable(slugs = ['default', 'halcyon']) {
  initProjects({
    ...mockBootstrap,
    isolation: true,
    projects: slugs.map((slug) => ({
      id: `019a0000-0000-7000-8000-${slug.padEnd(12, '0').slice(0, 12)}`,
      slug,
      name: slug,
      role: 'admin' as const,
      modules: [],
    })),
  });
}

beforeEach(() => {
  resetProjects();
});
afterEach(() => {
  resetProjects();
});

describe('segments', () => {
  it('knows the reserved shell segments of ADR-0112', () => {
    for (const word of [
      'inbox',
      'review',
      'search',
      'r',
      'settings',
      'admin',
      'join',
      'invite',
      'welcome',
      'setup',
      'mcp',
      'api',
      'auth',
      'login',
      'signup',
      'reset',
      'assets',
      'plugins',
    ]) {
      expect(RESERVED_SEGMENTS).toContain(word);
    }
  });

  it('a project segment is none of reserved, a module base path or a non-slug', () => {
    const modules = new Set(['tasks', 'crm']);
    expect(isProjectSegment('halcyon', modules)).toBe(true);
    expect(isProjectSegment('inbox', modules)).toBe(false);
    expect(isProjectSegment('signup', modules)).toBe(false);
    expect(isProjectSegment('reset', modules)).toBe(false);
    expect(isProjectSegment('tasks', modules)).toBe(false);
    expect(isProjectSegment('Halcyon', modules)).toBe(false);
    expect(isProjectSegment('a', modules)).toBe(false);
    expect(isProjectSegment('', modules)).toBe(false);
    expect(isProjectSegment('favicon.ico', modules)).toBe(false);
  });

  it('reads the first segment', () => {
    expect(firstSegment('/')).toBe('');
    expect(firstSegment('/halcyon')).toBe('halcyon');
    expect(firstSegment('/halcyon/crm/x')).toBe('halcyon');
  });

  it('reads the project slug of a public path', () => {
    const modules = new Set(['tasks']);
    expect(slugOfPublicPath('/halcyon/tasks', modules)).toBe('halcyon');
    expect(slugOfPublicPath('/halcyon', modules)).toBe('halcyon');
    expect(slugOfPublicPath('/tasks', modules)).toBeNull();
    expect(slugOfPublicPath('/inbox', modules)).toBeNull();
    expect(slugOfPublicPath('/', modules)).toBeNull();
  });
});

describe('projects not enabled: both directions are the identity', () => {
  it('leaves every URL alone before initProjects', () => {
    expect(path(input('/halcyon/crm/x?a=1#h'))).toBe('/halcyon/crm/x?a=1#h');
    expect(path(output('/tasks?view=list'))).toBe('/tasks?view=list');
    expect(path(output('/'))).toBe('/');
  });

  it('leaves every URL alone when bootstrap.isolation is false, with one project', () => {
    initProjects({ ...mockBootstrap, isolation: false });
    setCommittedSlug('default');
    expect(getProjectsState().enabled).toBe(false);
    expect(path(input('/default/tasks'))).toBe('/default/tasks');
    expect(path(output('/tasks'))).toBe('/tasks');
    expect(path(output('/'))).toBe('/');
  });
});

describe('input (public to internal)', () => {
  beforeEach(() => {
    enable();
  });

  it('strips a project slug', () => {
    expect(path(input('/halcyon/crm/x'))).toBe('/crm/x');
    expect(path(input('/halcyon/tasks'))).toBe('/tasks');
  });

  it('maps a project Home to /', () => {
    expect(path(input('/halcyon'))).toBe('/');
    expect(path(input('/halcyon/'))).toBe('/');
  });

  it('keeps the search and the hash', () => {
    expect(path(input('/halcyon/tasks?view=list&owner=me#row-3'))).toBe(
      '/tasks?view=list&owner=me#row-3',
    );
  });

  it('does not treat a module base path or a shell segment as a slug', () => {
    expect(path(input('/tasks/T-1'))).toBe('/tasks/T-1');
    expect(path(input('/crm'))).toBe('/crm');
    expect(path(input('/inbox/review'))).toBe('/inbox/review');
    expect(path(input('/admin/projects'))).toBe('/admin/projects');
    expect(path(input('/r/T-1'))).toBe('/r/T-1');
    expect(path(input('/'))).toBe('/');
  });

  it('leaves a path that is no slug alone (a 404 stays a 404)', () => {
    expect(path(input('/Not_A_Slug/tasks'))).toBe('/Not_A_Slug/tasks');
  });

  it('is pure: it never writes the store and never mutates its argument', () => {
    setCommittedSlug('default');
    const before = getProjectsState();
    const url = new URL('/halcyon/crm', URL_BASE);
    rewrite.input({ url });
    expect(url.pathname).toBe('/halcyon/crm');
    expect(getProjectsState()).toBe(before);
  });
});

describe('output (internal to public)', () => {
  beforeEach(() => {
    enable();
  });

  it('prefixes module paths with the committed project', () => {
    setCommittedSlug('halcyon');
    expect(path(output('/tasks'))).toBe('/halcyon/tasks');
    expect(path(output('/crm/companies/C-1'))).toBe('/halcyon/crm/companies/C-1');
  });

  it('prefixes Home', () => {
    setCommittedSlug('halcyon');
    expect(path(output('/'))).toBe('/halcyon');
  });

  it('never prefixes shell paths', () => {
    setCommittedSlug('halcyon');
    for (const href of [
      '/inbox',
      '/inbox/review',
      '/search?q=a',
      '/settings/profile',
      '/admin/projects',
      '/r/T-1',
      '/welcome',
      '/plugins/acme.scoring/panels/overview',
    ]) {
      expect(path(output(href))).toBe(href);
    }
  });

  it('does not rewrite a plugin panel path into a project path', () => {
    enable();
    setCommittedSlug('halcyon');
    expect(path(input('/plugins/acme.scoring/panels/overview'))).toBe(
      '/plugins/acme.scoring/panels/overview',
    );
    expect(path(output('/plugins/acme.scoring/panels/overview'))).toBe(
      '/plugins/acme.scoring/panels/overview',
    );
  });

  it('prefixes nothing while no project is committed', () => {
    expect(path(output('/tasks'))).toBe('/tasks');
    expect(path(output('/'))).toBe('/');
  });

  it('round-trips search and hash', () => {
    setCommittedSlug('halcyon');
    const out = output('/tasks?view=list&owner=me#row-3');
    expect(path(out)).toBe('/halcyon/tasks?view=list&owner=me#row-3');
    expect(path(input(path(out) ?? ''))).toBe('/tasks?view=list&owner=me#row-3');
  });

  it('is pure: it reads the committed slug and never writes the store', () => {
    setCommittedSlug('halcyon');
    const before: ProjectsState = getProjectsState();
    output('/tasks');
    input('/default/tasks');
    expect(getProjectsState()).toBe(before);
    expect(getProjectsState().committedSlug).toBe('halcyon');
  });

  it('reads a custom state source', () => {
    const custom = createProjectsRewrite({
      moduleBasePaths: MODULES,
      getState: () => ({ ...getProjectsState(), enabled: true, committedSlug: 'fernhill' }),
    });
    expect(path(custom.output({ url: new URL('/notes', URL_BASE) }))).toBe('/fernhill/notes');
  });
});
