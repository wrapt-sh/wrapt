import type { Bootstrap } from '@wrapt/api-client/platform';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { mockBootstrap } from '@/shell/mocks/user';
import {
  getProjectsState,
  initProjects,
  lastProjectKey,
  pickLastProject,
  readLastProject,
  resetProjects,
  setCommittedSlug,
  setResolution,
  subscribeProjects,
  writeLastProject,
} from './store';

const project = (slug: string, name: string): Bootstrap['projects'][number] => ({
  id: `019a0000-0000-7000-8000-0000000000${slug.length.toString().padStart(2, '0')}`,
  slug,
  name,
  role: 'member',
  modules: [],
});

function withProjects(isolation: boolean, slugs: string[]): Bootstrap {
  return {
    ...mockBootstrap,
    isolation,
    projects: slugs.map((s) => project(s, s.toUpperCase())),
  };
}

beforeEach(() => {
  localStorage.clear();
  resetProjects();
});
afterEach(() => {
  resetProjects();
});

describe('the projects store', () => {
  it('is disabled until initProjects runs', () => {
    expect(getProjectsState().enabled).toBe(false);
    expect(getProjectsState().projects).toEqual([]);
  });

  it('is enabled only when bootstrap.isolation is true', () => {
    initProjects(withProjects(false, ['default']));
    expect(getProjectsState().enabled).toBe(false);
    expect(getProjectsState().projects.map((p) => p.slug)).toEqual(['default']);
    initProjects(withProjects(true, ['default', 'halcyon']));
    expect(getProjectsState().enabled).toBe(true);
  });

  it('treats a bootstrap without the projects block as disabled', () => {
    const old = { ...mockBootstrap } as Partial<Bootstrap>;
    delete old.isolation;
    delete old.projects;
    initProjects(old as Bootstrap);
    expect(getProjectsState().enabled).toBe(false);
    expect(getProjectsState().projects).toEqual([]);
  });

  it('keeps the committed slug across a bootstrap refetch and forgets resolutions', () => {
    initProjects(withProjects(true, ['default', 'halcyon']));
    setCommittedSlug('halcyon');
    setResolution('orchard', { kind: 'no_access' });
    initProjects(withProjects(true, ['default', 'halcyon']));
    expect(getProjectsState().committedSlug).toBe('halcyon');
    expect(getProjectsState().resolutions).toEqual({});
  });

  it('notifies subscribers on a change and not after unsubscribe', () => {
    let calls = 0;
    const off = subscribeProjects(() => {
      calls += 1;
    });
    initProjects(withProjects(true, ['default']));
    setCommittedSlug('default');
    expect(calls).toBe(2);
    off();
    setCommittedSlug(null);
    expect(calls).toBe(2);
  });

  it('does not notify when the committed slug is unchanged', () => {
    initProjects(withProjects(true, ['default']));
    setCommittedSlug('default');
    let calls = 0;
    subscribeProjects(() => {
      calls += 1;
    });
    setCommittedSlug('default');
    expect(calls).toBe(0);
  });
});

describe('the last project', () => {
  it('is stored per user', () => {
    writeLastProject('u-1', 'halcyon');
    expect(localStorage.getItem(lastProjectKey('u-1'))).toBe('halcyon');
    expect(lastProjectKey('u-1')).toBe('wrapt.lastProject.u-1');
    expect(readLastProject('u-1')).toBe('halcyon');
    expect(readLastProject('u-2')).toBeNull();
  });

  it('picks the stored one when the person can still reach it', () => {
    initProjects(withProjects(true, ['default', 'halcyon']));
    writeLastProject(mockBootstrap.user.id, 'halcyon');
    expect(pickLastProject(getProjectsState())).toBe('halcyon');
  });

  it('falls back to the first project when the stored one is gone or archived', () => {
    initProjects(withProjects(true, ['default', 'halcyon']));
    writeLastProject(mockBootstrap.user.id, 'orchard');
    expect(pickLastProject(getProjectsState())).toBe('default');
  });

  it('is undefined when the person has no project', () => {
    initProjects(withProjects(true, []));
    expect(pickLastProject(getProjectsState())).toBeUndefined();
  });

  it('survives a storage that throws', () => {
    const getItem = vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('blocked');
    });
    try {
      expect(readLastProject('u-1')).toBeNull();
    } finally {
      getItem.mockRestore();
    }
  });
});
