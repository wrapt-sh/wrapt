import { QueryClient, useQuery } from '@tanstack/react-query';
import { use } from 'react';
import { getDataLayer } from '@/data/current';
import { ShellServicesContext } from '../services-context';
import { pluginAvailabilityQuery } from './queries';

// A leaf file on purpose: `shell/sdk` re-exports `usePluginEnabled`, and the SDK is imported by
// every module manifest, so this file must never reach `services.ts` or `modules/index.ts`
// (an import cycle: `defineModule is not a function`).

let fallbackClient: QueryClient | undefined;

/**
 * The data layer's query client; where no data layer is installed (a story, a bare test render)
 * a private one, so reading the install state never throws and the shell shows every module.
 */
export function availabilityClient(): QueryClient {
  try {
    return getDataLayer().queryClient;
  } catch {
    fallbackClient ??= new QueryClient();
    return fallbackClient;
  }
}

/**
 * The state of one plugin in an availability answer, or undefined when the answer has no such
 * row. An answer of an unexpected shape (a story mock) names no plugin, so it reads as enabled.
 */
export function pluginStateIn(data: unknown, plugin: string): string | undefined {
  const items = (data as { items?: unknown } | null | undefined)?.items;
  if (!Array.isArray(items)) return undefined;
  const row = (items as { id?: unknown; state?: unknown }[]).find((i) => i.id === plugin);
  return typeof row?.state === 'string' ? row.state : undefined;
}

/**
 * Whether one plugin is enabled, for module code that shows a link to or a query of another
 * plugin (Meetings, PL5). Enabled while the first read is pending, after an error and where no
 * shell services are installed (a story, a bare component test), so nothing changes until the
 * server says the plugin is off. Reactive like `usePluginStates`.
 */
export function usePluginEnabled(plugin: string): boolean {
  const services = use(ShellServicesContext);
  // Without services the query stays disabled: no request, no cached answer to read. Neither
  // does it start for '' (no plugin named), as `useRefPluginOff` asks for a ref with no plugin.
  const query = useQuery(
    {
      ...pluginAvailabilityQuery((services?.api ?? null) as never),
      enabled: services !== null && plugin !== '',
    },
    availabilityClient(),
  );
  const state = pluginStateIn(query.data, plugin);
  return (state ?? 'enabled') === 'enabled';
}
