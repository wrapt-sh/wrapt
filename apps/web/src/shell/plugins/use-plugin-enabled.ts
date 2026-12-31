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

/** The modules of this build, as far as the plugin states read them. */
type Modules = readonly { id: string; plugin?: string | undefined }[];

/**
 * Whether a plugin counts as enabled. One that no answer names yet counts as enabled, so the first
 * paint is the one of an all-enabled install. A build without plugins turns that around: there the
 * server names every plugin that somebody installed, so one it does not name is not installed,
 * unless its module is part of the build (Threads, Loops).
 */
export function pluginIsOn(state: string | undefined, plugin: string, modules: Modules): boolean {
  if (state !== undefined) return state === 'enabled';
  return !__WRAPT_CORE__ || plugin === '' || modules.some((m) => (m.plugin ?? m.id) === plugin);
}

/**
 * Whether one plugin is enabled, for module code that shows a link to or a query of another
 * plugin (Meetings, PL5). Enabled while the first read is pending, after an error and where no
 * shell services are installed (a story, a bare component test), so nothing changes until the
 * server says the plugin is off. Reactive like `usePluginStates`.
 */
export function usePluginEnabled(plugin: string): boolean {
  // It does not ask the server for '' (no plugin named), as `useRefPluginOff` does for a ref with
  // no plugin.
  return usePluginCheck(plugin !== '')(plugin);
}

/** {@link usePluginEnabled} for code that goes through a list of plugins. */
export function usePluginCheck(ask = true): (plugin: string) => boolean {
  const services = use(ShellServicesContext);
  // Without services the query stays disabled: no request, no cached answer to read.
  const query = useQuery(
    {
      ...pluginAvailabilityQuery((services?.api ?? null) as never),
      enabled: services !== null && ask,
    },
    availabilityClient(),
  );
  return (plugin) =>
    services === null ||
    pluginIsOn(pluginStateIn(query.data, plugin), plugin, services.registry.modules);
}
