import type { ModuleManifest } from '@/shell/sdk/manifest';
import { pluginOf } from '@/shell/plugins/use-plugin-states';
import type { PluginView } from './api';
import { canEnableTogether, enabledDependents } from './chain';

export type PluginRow = PluginView;
export type PluginState = PluginRow['state'];
export type PluginAction = 'enable' | 'disable' | 'remove' | 'purge';

/** Whether a button is shown, whether it can be pressed, and why not (shown beside it). */
export interface ActionState {
  offered: boolean;
  enabled: boolean;
  reason?: string;
}

export type PluginActions = Record<PluginAction, ActionState>;

const STATE_LABELS: Record<PluginState, string> = {
  enabled: 'Enabled',
  disabled: 'Disabled',
  maintenance: 'Maintenance',
  purged: 'Purged',
};

export const stateLabel = (state: PluginState): string => STATE_LABELS[state];

/** By name, then id; a new array. */
export function sortPlugins(plugins: readonly PluginRow[]): PluginRow[] {
  return [...plugins].sort(
    (a, b) =>
      a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }) || a.id.localeCompare(b.id),
  );
}

/** The plugins that require this one, in list order (derived; the API has no such field). */
export function dependentsOf(
  plugin: Pick<PluginRow, 'id'>,
  all: readonly PluginRow[],
): PluginRow[] {
  return all.filter((p) => p.requires.includes(plugin.id));
}

/** A web module a plugin provides, labelled for the drawer. */
export interface ProvidedModule {
  id: string;
  label: string;
}

/** The registry modules whose plugin (the manifest's `plugin`, else the module id) is this one. */
export function modulesProvided(
  plugin: Pick<PluginRow, 'id'>,
  modules: readonly Pick<ModuleManifest, 'id' | 'plugin' | 'label'>[],
): ProvidedModule[] {
  return modules
    .filter((m) => pluginOf(m) === plugin.id)
    .map((m) => ({ id: m.id, label: m.label }));
}

const NOT: ActionState = { offered: false, enabled: false };
const YES: ActionState = { offered: true, enabled: true };

const NOT_REMOVABLE =
  'Not removable yet: other parts of Wrapt still depend on it. Disable is the switch.';

/**
 * Which actions the screen offers, from API fields only, so it never offers what the server
 * certainly refuses. Only enabled dependents block Disable and Remove, as on the server.
 */
export function actionsFor(plugin: PluginRow, all: readonly PluginRow[]): PluginActions {
  const none: PluginActions = { enable: NOT, disable: NOT, remove: NOT, purge: NOT };
  const nameOf = (id: string) => all.find((p) => p.id === id)?.name ?? id;

  if (plugin.core) {
    return {
      ...none,
      purge: { offered: false, enabled: false, reason: 'Core plugin. It cannot be switched off.' },
    };
  }

  const directDependents = dependentsOf(plugin, all).filter((p) => p.state === 'enabled');
  // A foundation takes the plugins that need it down with it, after the chain dialog asked.
  const dependentsRule: ActionState =
    directDependents.length === 0 ||
    (plugin.foundation === true && enabledDependents(plugin, all).length > 0)
      ? YES
      : {
          offered: true,
          enabled: false,
          reason: `Required by ${directDependents.map((p) => p.name).join(', ')}`,
        };
  // Requirements that are off are switched on in the same step when they all can be.
  const together = canEnableTogether(plugin, all);
  const enableRule: ActionState = together.ok
    ? YES
    : {
        offered: true,
        enabled: false,
        reason: `Needs ${together.blockers.map(nameOf).join(', ')} enabled first`,
      };

  switch (plugin.state) {
    case 'enabled':
      return {
        ...none,
        disable: dependentsRule,
        remove: plugin.removable ? dependentsRule : { ...NOT, reason: NOT_REMOVABLE },
      };
    case 'disabled':
      return {
        ...none,
        enable: enableRule,
        remove: plugin.removable ? YES : { ...NOT, reason: NOT_REMOVABLE },
      };
    case 'maintenance':
      return { ...none, enable: enableRule, purge: YES };
    case 'purged':
      return {
        ...none,
        enable: {
          offered: false,
          enabled: false,
          reason: 'Purged. Install it again from a marketplace.',
        },
      };
  }
}
