import { useMemo } from 'react';
import { usePluginDisabledModules } from '../plugins/use-plugin-states';
import { useShellServices } from '../services';
import type { ModuleManifest } from '../sdk/manifest';
import type { WorkspaceProject } from './api';
import { projectOf, useProjectsState } from './selectors';
import type { BootstrapProject, ProjectsState } from './store';

export {
  currentProjectSlug,
  projectOf,
  projectSlugOf,
  useCurrentProject,
  useProjectSlug,
  useProjects,
  useProjectsState,
} from './selectors';

/** What a module screen shows in the current project (plan D3). */
export type ProjectGate =
  | { kind: 'ok' }
  | { kind: 'no_access'; slug: string }
  | { kind: 'archived'; project: WorkspaceProject }
  | { kind: 'module_off'; project: BootstrapProject; module: string };

const OK: ProjectGate = { kind: 'ok' };

/**
 * The state of the current project for a module (`moduleId` of the manifest; none for Home):
 * the guard's refusal, the archived banner, or the module-off state read from
 * `bootstrap.projects[].modules`. Always `ok` while projects are not enabled.
 */
export function projectGateOf(state: ProjectsState, moduleId: string | undefined): ProjectGate {
  if (!state.enabled || state.committedSlug === null) return OK;
  const resolution = state.resolutions[state.committedSlug];
  if (resolution?.kind === 'no_access') return { kind: 'no_access', slug: state.committedSlug };
  if (resolution?.kind === 'archived') return { kind: 'archived', project: resolution.project };
  const project = projectOf(state);
  if (project && moduleId !== undefined) {
    const entry = project.modules.find((m) => m.id === moduleId);
    if (entry?.enabled === false) return { kind: 'module_off', project, module: moduleId };
  }
  return OK;
}

export function useProjectGate(moduleId: string | undefined): ProjectGate {
  const state = useProjectsState();
  return projectGateOf(state, moduleId);
}

const NONE: readonly string[] = [];

/**
 * The module ids switched off in the current project (`bootstrap.projects[].modules`), reactive.
 * Empty while projects are not enabled or the slug is not in the bootstrap.
 */
export function useDisabledModules(): readonly string[] {
  const state = useProjectsState();
  const project = projectOf(state);
  const enabled = state.enabled;
  return useMemo(() => {
    if (!enabled || !project) return NONE;
    return project.modules.filter((m) => !m.enabled).map((m) => m.id);
  }, [enabled, project]);
}

/**
 * The module ids the shell hides: those switched off in the current project plus those whose
 * plugin is not enabled (PL2). Feeds `buildNav` and the palette; with every plugin enabled it is
 * `useDisabledModules()` itself.
 */
export function useHiddenModules(): readonly string[] {
  const projectOff = useDisabledModules();
  const pluginOff = usePluginDisabledModules();
  return useMemo(() => {
    if (pluginOff.length === 0) return projectOff;
    if (projectOff.length === 0) return pluginOff;
    return [...new Set([...projectOff, ...pluginOff])];
  }, [projectOff, pluginOff]);
}

/**
 * The registry's modules visible to the viewer minus the current project's disabled ones and
 * those of plugins that are not enabled (plan D5a, PL2). Home slots use it instead of
 * `registry.visibleModules`.
 */
export function useProjectModules(): readonly ModuleManifest[] {
  const { registry, user, features } = useShellServices();
  const disabled = useHiddenModules();
  return useMemo(
    () =>
      registry
        .visibleModules({ role: user.role, features })
        .filter((m) => !disabled.includes(m.id)),
    [registry, user.role, features, disabled],
  );
}
