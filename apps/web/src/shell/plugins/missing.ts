import { parseRef } from '@wrapt/api-client/refs';
import type { ModuleRegistry } from '../registry';
import type { FirstPartyPlugin } from './first-party';
import { FIRST_PARTY_PLUGINS } from './first-party.gen';
import { pluginAvailabilityQuery } from './queries';
import { refPlugin } from './ref-plugins';
import { availabilityClient, pluginIsOn, pluginStateIn } from './use-plugin-enabled';

// An old link can lead to a plugin that this Wrapt does not have. These two say which plugin it is,
// so that the screen can name it instead of answering "Not found".

/** The plugin whose pages are at `pathname` (`/tasks/T-12`), when it is not installed here. */
export function missingPluginAt(
  pathname: string,
  registry: Pick<ModuleRegistry, 'modules'>,
): FirstPartyPlugin | undefined {
  const base = `/${pathname.split('/')[1] ?? ''}`;
  if (registry.modules.some((module) => module.basePath === base)) return undefined;
  return FIRST_PARTY_PLUGINS.find((plugin) => plugin.path === base);
}

/**
 * Whether a list of modules that a screen keeps (a filter, a scope, a switch) shows the module
 * `id`. It leaves out the module of a plugin that is not installed, in a build without plugins; the
 * build with all of them shows every one, as before.
 */
export const moduleIsHere = (id: string, registry: Pick<ModuleRegistry, 'modules'>): boolean =>
  !__WRAPT_CORE__ || missingPluginAt(`/${id}`, registry) === undefined;

/** The plugin that a ref belongs to (`T-12`), when it is not installed here. */
export function missingPluginOfRef(
  ref: string,
  registry: Pick<ModuleRegistry, 'modules' | 'refSpecFor'>,
): FirstPartyPlugin | undefined {
  const id = refPlugin(ref);
  const parsed = parseRef(ref);
  if (id === undefined || !parsed.ok || parsed.value.type !== 'key') return undefined;
  if (registry.refSpecFor(parsed.value.prefix) !== undefined) return undefined;
  const answer = availabilityClient().getQueryData(pluginAvailabilityQuery(null as never).queryKey);
  // A plugin that the server names is installed, whatever its state.
  const state = pluginStateIn(answer, id);
  if (state !== undefined || pluginIsOn(state, id, registry.modules)) return undefined;
  return FIRST_PARTY_PLUGINS.find((plugin) => plugin.id === id);
}
