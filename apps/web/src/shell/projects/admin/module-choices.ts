import { useMemo } from 'react';
import {
  isPluginEnabled,
  pluginOf,
  usePluginStates,
  type PluginStates,
} from '@/shell/plugins/use-plugin-states';
import type { ModuleManifest } from '@/shell/sdk/manifest';
import { useShellServices } from '@/shell/services';
import { useProjects } from '../selectors';
import type { BootstrapProject } from '../store';
import { PROJECT_MODULES, moduleLabel } from './labels';

/** One module the New project dialog offers: a project switch whose plugin is installed. */
export interface ModuleChoice {
  id: string;
  label: string;
}

/**
 * The modules a new project can switch, in the Modules tab's order: the server's switchable
 * modules (every project in the bootstrap lists them; `PROJECT_MODULES` before any is known),
 * limited to those this Wrapt has (a registered manifest) and whose plugin is enabled. A module
 * of a plugin that is off, maintained or purged is left out: it is not installed here.
 */
export function moduleChoices(
  projects: readonly Pick<BootstrapProject, 'modules'>[],
  manifests: readonly Pick<ModuleManifest, 'id' | 'plugin' | 'label'>[],
  states: PluginStates,
): ModuleChoice[] {
  const listed = new Set(projects.flatMap((p) => p.modules.map((m) => m.id)));
  const switchable = listed.size > 0 ? listed : new Set(PROJECT_MODULES.map((m) => m.id));
  const order = PROJECT_MODULES.map((m) => m.id);
  const rank = (id: string) => {
    const at = order.indexOf(id);
    return at === -1 ? order.length : at;
  };
  return manifests
    .filter((m) => switchable.has(m.id) && isPluginEnabled(states, pluginOf(m)))
    .map((m) => ({
      id: m.id,
      label: PROJECT_MODULES.some((known) => known.id === m.id) ? moduleLabel(m.id) : m.label,
    }))
    .sort((a, b) => rank(a.id) - rank(b.id) || a.label.localeCompare(b.label));
}

/** {@link moduleChoices} for the running app: reactive to the plugin states and the bootstrap. */
export function useModuleChoices(): ModuleChoice[] {
  const { registry } = useShellServices();
  const { projects } = useProjects();
  const states = usePluginStates();
  return useMemo(
    () => moduleChoices(projects, registry.modules, states),
    [projects, registry, states],
  );
}
