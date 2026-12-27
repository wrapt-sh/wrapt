import { useSyncExternalStore } from 'react';
import {
  getProjectsState,
  subscribeProjects,
  type BootstrapProject,
  type ProjectsState,
} from './store';

// A leaf: imports neither the SDK nor the modules nor `../services`, so `shell/sdk/index.ts` can
// re-export from it without an import cycle through the module registry (`@/modules` imports the
// SDK).

/** The projects state, reactive. */
export function useProjectsState(): ProjectsState {
  return useSyncExternalStore(subscribeProjects, getProjectsState, getProjectsState);
}

/** The caller's projects from the bootstrap and whether the project shell is on (isolation). */
export function useProjects(): { enabled: boolean; projects: readonly BootstrapProject[] } {
  const { enabled, projects } = useProjectsState();
  return { enabled, projects };
}

/**
 * The project of the committed public URL (module screens read it from here, PJ3 to PJ7). While
 * isolation is off it is the one Default project. `undefined` for a slug that is not in the
 * bootstrap (an archived project the person opened, or one they cannot open).
 */
export function projectOf(state: ProjectsState): BootstrapProject | undefined {
  if (!state.enabled) return state.projects[0];
  return accessOf(state, state.committedSlug);
}

/**
 * The project of a slug: the bootstrap's, else the one the guard resolved (archived, or visible
 * only to a workspace admin) with its id, name, role and module states.
 */
function accessOf(state: ProjectsState, slug: string | null): BootstrapProject | undefined {
  if (slug === null) return undefined;
  const listed = state.projects.find((p) => p.slug === slug);
  if (listed) return listed;
  const resolution = state.resolutions[slug];
  return resolution && resolution.kind !== 'no_access' ? resolution.access : undefined;
}

export function useCurrentProject(): BootstrapProject | undefined {
  return projectOf(useProjectsState());
}

/**
 * The slug a module sends as `project` (PJ7): the current project's while isolation is on, else
 * `undefined` (nothing is sent and the server answers as before). Not reactive: a module reads it
 * when it builds a query, and keeps the slug in the query key (plan decision 16).
 */
export function currentProjectSlug(): string | undefined {
  const state = getProjectsState();
  return state.enabled ? projectOf(state)?.slug : undefined;
}

/**
 * The `project` (slug) a module's list, search and aggregate requests carry: the current project
 * while isolation is on, `undefined` (send nothing) while it is off or the slug is not in the
 * bootstrap (ADR-0112: a multi-project caller gets 422 without it; the single-project path
 * behaves as today).
 */
export function projectSlugOf(state: ProjectsState): string | undefined {
  return state.enabled ? projectOf(state)?.slug : undefined;
}

export function useProjectSlug(): string | undefined {
  return projectSlugOf(useProjectsState());
}
