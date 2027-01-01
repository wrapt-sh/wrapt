import { useQuery } from '@tanstack/react-query';
import { use, useMemo } from 'react';
import { ShellServicesContext } from '../services-context';
import { pluginAvailabilityQuery } from './queries';
import { availabilityClient } from './use-plugin-enabled';

// A leaf like `use-plugin-enabled`: `shell/sdk` re-exports it, so it reads the shell services
// through their context file only.

/** One enabled plugin: its id and the name the person knows it by. */
export interface EnabledPlugin {
  id: string;
  name: string;
}

/** A plugin without a module manifest (Shell, Mail) is named from its id: `web-analytics` is "Web analytics". */
function fromId(id: string): string {
  const words = id.replace(/-/g, ' ');
  return words.charAt(0).toUpperCase() + words.slice(1);
}

/** The name of a plugin: the label of its first module manifest, else made from the id. */
export function usePluginName(id: string): string {
  const modules = use(ShellServicesContext)?.registry.modules;
  return modules?.find((m) => (m.plugin ?? m.id) === id)?.label ?? fromId(id);
}

/**
 * The plugins that are enabled right now, for a screen that tells the person what tools a thread
 * has (the composer's *Plugins* panel). Ids come from `GET /api/v1/plugins/availability`, which
 * members may read; the name is the label of the plugin's first module manifest, else made from the id.
 * Empty until the first answer, after an error and where no shell services are installed.
 */
export function useEnabledPlugins(): readonly EnabledPlugin[] {
  const services = use(ShellServicesContext);
  const query = useQuery(
    { ...pluginAvailabilityQuery((services?.api ?? null) as never), enabled: services !== null },
    availabilityClient(),
  );
  const modules = services?.registry.modules;
  const items = query.data?.items;
  return useMemo(() => {
    const label = new Map<string, string>();
    for (const m of modules ?? []) {
      const plugin = m.plugin ?? m.id;
      if (!label.has(plugin)) label.set(plugin, m.label);
    }
    return (items ?? [])
      .filter((i) => i.state === 'enabled')
      .map((i) => ({ id: i.id, name: label.get(i.id) ?? fromId(i.id) }));
  }, [items, modules]);
}
