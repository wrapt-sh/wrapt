import { useQuery } from '@tanstack/react-query';
import { useMemo } from 'react';
import type { ModuleManifest } from '../sdk/manifest';
import { useShellServices } from '../services';
import { pluginAvailabilityQuery, type PluginState } from './queries';
import { availabilityClient } from './use-plugin-enabled';

export { usePluginEnabled } from './use-plugin-enabled';

/** The plugin ids and their states of the last successful read. */
export type PluginStates = ReadonlyMap<string, PluginState>;

const NO_STATES: PluginStates = new Map();
const NONE: readonly string[] = [];

/** The plugin that owns a module: the manifest's `plugin`, else its id (first-party). */
export const pluginOf = (manifest: Pick<ModuleManifest, 'id' | 'plugin'>): string =>
  manifest.plugin ?? manifest.id;

/**
 * Whether a plugin counts as enabled. Everything that is not known to be off is enabled: before
 * the first answer, after a failed read (a guest's 403 included) and for an id the server does not
 * list, so the first paint is the one of an all-enabled install.
 */
export const isPluginEnabled = (states: PluginStates, plugin: string): boolean =>
  (states.get(plugin) ?? 'enabled') === 'enabled';

/** The ids of the modules whose plugin is not enabled, in registry order. */
export function pluginDisabledModules(
  modules: readonly Pick<ModuleManifest, 'id' | 'plugin'>[],
  states: PluginStates,
): readonly string[] {
  if (states.size === 0) return NONE;
  const off = modules.filter((m) => !isPluginEnabled(states, pluginOf(m))).map((m) => m.id);
  return off.length === 0 ? NONE : off;
}

/**
 * The install state of every plugin (`GET /api/v1/plugins/availability`), polled every 30 s and
 * on window focus. While the first read is pending, after an error and for a guest the map is
 * empty (all enabled); a failed refresh keeps the previous answer. Reactive: a plugin switched
 * off and on again moves its modules out of and back into the shell without a remount.
 */
export function usePluginStates(): PluginStates {
  return usePluginAnswer().states;
}

/** {@link usePluginStates}, and whether the server has answered or failed to (`asked`). */
export function usePluginAnswer(): { states: PluginStates; asked: boolean } {
  const { api } = useShellServices();
  // The data layer's client, not the nearest provider: the shell hooks that read this one also
  // render in tests and stories that bring no `QueryClientProvider`.
  const query = useQuery(pluginAvailabilityQuery(api), availabilityClient());
  const items = query.data?.items;
  const states = useMemo(
    () => (items === undefined ? NO_STATES : new Map(items.map((i) => [i.id, i.state]))),
    [items],
  );
  return { states, asked: !query.isPending };
}

/** The ids of the modules whose plugin is not enabled right now, reactive. */
export function usePluginDisabledModules(): readonly string[] {
  const { registry } = useShellServices();
  const states = usePluginStates();
  return useMemo(() => pluginDisabledModules(registry.modules, states), [registry, states]);
}
