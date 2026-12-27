import { act, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { mockBootstrap } from '@/shell/mocks/user';
import {
  currentProjectSlug,
  projectGateOf,
  useCurrentProject,
  useDisabledModules,
  useProjectGate,
  useProjects,
  useProjectSlug,
} from './current';
import {
  getProjectsState,
  initProjects,
  resetProjects,
  setCommittedSlug,
  setResolution,
} from './store';
import type { WorkspaceProject } from './api';

const mod = (id: string, enabled: boolean) => ({ id, enabled });
const ORCHARD_ID = '019a0000-0000-7000-8000-000000000003';

function boot(isolation: boolean) {
  initProjects({
    ...mockBootstrap,
    isolation,
    projects: [
      {
        id: '019a0000-0000-7000-8000-000000000001',
        slug: 'default',
        name: 'Default',
        role: 'admin',
        modules: [mod('tasks', true)],
      },
      {
        id: '019a0000-0000-7000-8000-000000000002',
        slug: 'halcyon',
        name: 'Halcyon',
        role: 'member',
        modules: [mod('tasks', true), mod('meetings', false)],
      },
    ],
  });
}

beforeEach(() => {
  resetProjects();
});
afterEach(() => {
  resetProjects();
});

describe('a project the guard resolved (M2)', () => {
  it('is the current project with its identity, role and module states', () => {
    boot(true);
    setCommittedSlug('orchard');
    setResolution('orchard', {
      kind: 'archived',
      project: { slug: 'orchard', status: 'archived', name: 'Orchard' } as WorkspaceProject,
      access: {
        id: ORCHARD_ID,
        slug: 'orchard',
        name: 'Orchard',
        role: 'admin',
        modules: [mod('tasks', true), mod('meetings', false)],
      },
    });
    const { result } = renderHook(() => ({
      project: useCurrentProject(),
      disabled: useDisabledModules(),
    }));
    expect(result.current.project).toMatchObject({
      slug: 'orchard',
      name: 'Orchard',
      role: 'admin',
    });
    expect(result.current.disabled).toEqual(['meetings']);
  });
});

describe('useProjects and useCurrentProject', () => {
  it('lists the bootstrap projects', () => {
    boot(true);
    const { result } = renderHook(() => useProjects());
    expect(result.current.enabled).toBe(true);
    expect(result.current.projects.map((p) => p.name)).toEqual(['Default', 'Halcyon']);
  });

  it('follows the committed slug', () => {
    boot(true);
    setCommittedSlug('halcyon');
    const { result } = renderHook(() => useCurrentProject());
    expect(result.current?.name).toBe('Halcyon');
    act(() => {
      setCommittedSlug('default');
    });
    expect(result.current?.name).toBe('Default');
  });

  it('is the one project while isolation is off', () => {
    boot(false);
    setCommittedSlug('halcyon');
    const { result } = renderHook(() => useCurrentProject());
    expect(result.current?.slug).toBe('default');
  });

  it('is undefined for a slug that is not in the bootstrap', () => {
    boot(true);
    setCommittedSlug('orchard');
    const { result } = renderHook(() => useCurrentProject());
    expect(result.current).toBeUndefined();
  });
});

describe('currentProjectSlug', () => {
  it('is undefined before the bootstrap', () => {
    expect(currentProjectSlug()).toBeUndefined();
  });

  it('follows the committed slug outside React', () => {
    boot(true);
    setCommittedSlug('halcyon');
    expect(currentProjectSlug()).toBe('halcyon');
    setCommittedSlug('default');
    expect(currentProjectSlug()).toBe('default');
  });

  it('is undefined while isolation is off: nothing is sent and the server answers as before', () => {
    boot(false);
    setCommittedSlug('halcyon');
    expect(currentProjectSlug()).toBeUndefined();
  });

  it('is undefined for a slug that is not in the bootstrap', () => {
    boot(true);
    setCommittedSlug('orchard');
    expect(currentProjectSlug()).toBeUndefined();
  });
});

describe('the project gate', () => {
  const archived = { slug: 'orchard', status: 'archived', name: 'Orchard' } as WorkspaceProject;

  it('is ok for a project with the module on', () => {
    boot(true);
    setCommittedSlug('halcyon');
    expect(projectGateOf(getProjectsState(), 'tasks').kind).toBe('ok');
  });

  it('is module_off for a module that is off in the project', () => {
    boot(true);
    setCommittedSlug('halcyon');
    expect(projectGateOf(getProjectsState(), 'meetings')).toMatchObject({
      kind: 'module_off',
      module: 'meetings',
    });
  });

  it('never blocks Home (no module)', () => {
    boot(true);
    setCommittedSlug('halcyon');
    expect(projectGateOf(getProjectsState(), undefined).kind).toBe('ok');
  });

  it('is no_access when the guard recorded a refusal', () => {
    boot(true);
    setCommittedSlug('fernhill');
    setResolution('fernhill', { kind: 'no_access' });
    expect(projectGateOf(getProjectsState(), 'tasks')).toEqual({
      kind: 'no_access',
      slug: 'fernhill',
    });
  });

  it('is archived for an archived project, also on a module that is on', () => {
    boot(true);
    setCommittedSlug('orchard');
    setResolution('orchard', {
      kind: 'archived',
      project: archived,
      access: { id: ORCHARD_ID, slug: 'orchard', name: 'Orchard', role: 'member', modules: [] },
    });
    expect(projectGateOf(getProjectsState(), 'tasks')).toMatchObject({ kind: 'archived' });
  });

  it('is always ok while projects are not enabled', () => {
    boot(false);
    setCommittedSlug('halcyon');
    expect(projectGateOf(getProjectsState(), 'meetings').kind).toBe('ok');
  });

  it('is reactive', () => {
    boot(true);
    setCommittedSlug('default');
    const { result } = renderHook(() => useProjectGate('meetings'));
    expect(result.current.kind).toBe('ok');
    act(() => {
      setCommittedSlug('halcyon');
    });
    expect(result.current.kind).toBe('module_off');
  });
});

describe('useProjectSlug', () => {
  it('is the slug of the current project while isolation is on', () => {
    boot(true);
    setCommittedSlug('halcyon');
    const { result } = renderHook(() => useProjectSlug());
    expect(result.current).toBe('halcyon');
  });

  it('is undefined while isolation is off', () => {
    boot(false);
    const { result } = renderHook(() => useProjectSlug());
    expect(result.current).toBeUndefined();
  });

  it('is undefined for a slug that is not in the bootstrap', () => {
    boot(true);
    setCommittedSlug('orchard');
    const { result } = renderHook(() => useProjectSlug());
    expect(result.current).toBeUndefined();
  });
});
