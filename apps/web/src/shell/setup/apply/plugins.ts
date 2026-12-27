import { ApiError, newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { postPlugin, type PluginList, type PluginView } from '@/shell/admin/plugins/api';
import { missingRequirements } from '@/shell/admin/plugins/chain';
import { writeErrorMessage } from '@/shell/states/write-error';
import { PLUGIN_GROUPS } from '../plan/catalog';
import { StepFailure } from './failure';

/** The plugins that follow the answer, in the order of the screen; every other is left alone. */
const TILES: readonly string[] = PLUGIN_GROUPS.flatMap((group) => group.plugins.map((p) => p.id));

/**
 * Switches the tiles of "What Wrapt includes" to the answer (D10): on when chosen and not on, off
 * when on and not chosen. An id the server does not list is skipped, and every plugin that
 * is not a tile is left as it is.
 *
 * - **Off first.** A tile that is not chosen but that a plugin still on requires stays on
 *   (`409 plugin_required_by`): it is needed, so that is not a failure.
 * - **Then on, requirements first,** each with the requirements it still needs. The list is
 *   read again before each one, and the enable sends exactly those ids as `with_requirements`,
 *   as Admin, Plugins does. CRM, Campaigns and Revenue need Directory, which the local preset
 *   leaves off.
 * - **A refusal that remains fails the step,** naming the plugin, so the person's choice is never
 *   dropped in silence.
 */
export async function applyPlugins(api: PlatformApi, chosen: readonly string[]): Promise<void> {
  const read = async () => unwrap(await api.request<PluginList>('GET', '/api/v1/plugins')).items;
  const first = await read();
  const tiles = TILES.flatMap(
    (id) => first.find((plugin) => plugin.id === id && plugin.state !== 'purged') ?? [],
  );
  const wanted = new Set(chosen);
  for (const plugin of tiles.filter((p) => !wanted.has(p.id) && p.state === 'enabled').reverse()) {
    try {
      await postPlugin(api, 'disable', plugin.id, newIdempotencyKey());
    } catch (error) {
      if (!(error instanceof ApiError && error.kind === 'conflict')) throw error;
    }
  }
  const on = tiles.filter((p) => wanted.has(p.id) && p.state !== 'enabled');
  for (const id of requirementsFirst(on).map((p) => p.id)) {
    const all = await read();
    const plugin = all.find((p) => p.id === id);
    if (plugin === undefined || plugin.state === 'enabled') continue;
    const needs = missingRequirements(plugin, all).missing.map((p) => p.id);
    try {
      await postPlugin(
        api,
        'enable',
        id,
        newIdempotencyKey(),
        needs.length > 0 ? { with_requirements: needs } : undefined,
      );
    } catch (error) {
      if (!(error instanceof ApiError)) throw error;
      throw new StepFailure(
        `Wrapt could not turn on ${plugin.name}: ${writeErrorMessage(error, `turn on ${plugin.name}`)}`,
      );
    }
  }
}

/** Orders plugins so that each comes after the ones of the list it requires; a cycle keeps list order. */
function requirementsFirst(plugins: readonly PluginView[]): PluginView[] {
  const ids = new Set(plugins.map((p) => p.id));
  const placed = new Set<string>();
  const out: PluginView[] = [];
  let rest = [...plugins];
  while (rest.length > 0) {
    const ready = rest.filter((p) => p.requires.every((r) => !ids.has(r) || placed.has(r)));
    const take = ready.length > 0 ? ready : rest;
    for (const p of take) {
      placed.add(p.id);
      out.push(p);
    }
    rest = rest.filter((p) => !take.includes(p));
  }
  return out;
}
