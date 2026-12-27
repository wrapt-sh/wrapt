import { useQuery } from '@tanstack/react-query';
import { useMemo } from 'react';
import { useShellServices } from '../../services';
import { pluginAvailabilityQuery, type PluginAvailabilityList } from '../queries';
import { availabilityClient } from '../use-plugin-enabled';

/** One iframe panel of an enabled service plugin, from the shell's availability answer. */
export interface PluginPanelEntry {
  /** The plugin id. */
  plugin: string;
  /** The panel id, unique within the plugin. */
  id: string;
  /** The title shown in the host. */
  title: string;
  /** The absolute iframe source. */
  url: string;
}

const NONE: readonly PluginPanelEntry[] = [];

/** The route of a panel (PL8-2): the rail entry, the Admin Service section and the page share it. */
export const panelPath = (panel: Pick<PluginPanelEntry, 'plugin' | 'id'>): string =>
  `/plugins/${encodeURIComponent(panel.plugin)}/panels/${encodeURIComponent(panel.id)}`;

/** A panel is only ever framed from an http or https address, whatever the server sent. */
function isHttpUrl(value: string): boolean {
  try {
    const { protocol } = new URL(value);
    return protocol === 'https:' || protocol === 'http:';
  } catch {
    return false;
  }
}

/** The panels of the enabled plugins of an availability answer, in answer order. */
export function panelsIn(
  items: PluginAvailabilityList['items'] | undefined,
): readonly PluginPanelEntry[] {
  if (items === undefined) return NONE;
  return items
    .filter((item) => item.state === 'enabled')
    .flatMap((item) =>
      (item.panels ?? [])
        .filter((panel) => isHttpUrl(panel.url))
        .map((panel) => ({
          plugin: item.id,
          id: panel.id,
          title: panel.title,
          url: panel.url,
        })),
    );
}

/** One panel of one plugin, or undefined. */
export function findPanel(
  panels: readonly PluginPanelEntry[],
  plugin: string,
  id: string,
): PluginPanelEntry | undefined {
  return panels.find((panel) => panel.plugin === plugin && panel.id === id);
}

/** The panel lookup for the route: `loading` until the first answer, then ready or unavailable. */
export type PanelLookup =
  { status: 'loading' } | { status: 'unavailable' } | { status: 'ready'; panel: PluginPanelEntry };

function useAvailability() {
  const { api } = useShellServices();
  // The same query as `usePluginStates`: the shell's one availability read, no request of its own.
  return useQuery(pluginAvailabilityQuery(api), availabilityClient());
}

/**
 * The panels of the enabled service plugins, from the availability answer the shell already
 * polls. Empty before the first answer, after an error and for a guest.
 */
export function usePluginPanels(): readonly PluginPanelEntry[] {
  const items = useAvailability().data?.items;
  return useMemo(() => panelsIn(items), [items]);
}

/** Looks one panel up for the panel route. A failed first read is `unavailable`. */
export function usePluginPanel(plugin: string, id: string): PanelLookup {
  const query = useAvailability();
  const items = query.data?.items;
  const panels = useMemo(() => panelsIn(items), [items]);
  const panel = findPanel(panels, plugin, id);
  if (panel) return { status: 'ready', panel };
  if (query.isPending) return { status: 'loading' };
  return { status: 'unavailable' };
}
