import type { PlatformApi } from '@/data/api';
import { auxQueryOptions, listQueryOptions } from '@/data/bound-queries';
import { initProjects } from './store';
import type { ProjectList, ProjectsScope, WorkspaceProject } from './api';

/**
 * The project reads (the `shell` scope). Keys: `['shell','list','projects',{scope}]` and
 * `['shell','aux','project',{slug}]`.
 */
export const projectsListQuery = (api: PlatformApi, scope: ProjectsScope = 'mine') =>
  listQueryOptions<ProjectList>({
    module: 'shell',
    collection: 'projects',
    params: { scope },
    fetch: (signal) =>
      api.request<ProjectList>('GET', '/api/v1/projects', {
        signal,
        ...(scope === 'all' ? { query: { scope: 'all' } } : {}),
      }),
  });

export const projectQuery = (api: PlatformApi, slug: string) =>
  auxQueryOptions<WorkspaceProject>({
    module: 'shell',
    name: 'project',
    params: { slug },
    fetch: (signal) =>
      api.request<WorkspaceProject>('GET', '/api/v1/projects/{slug}', {
        signal,
        pathParams: { slug },
      }),
  });

/**
 * Reads the bootstrap again and feeds the project store: the switcher and the nav follow a new,
 * renamed, archived or re-switched project without a reload.
 */
export async function refreshProjects(api: PlatformApi): Promise<void> {
  initProjects(await api.getBootstrap());
}
