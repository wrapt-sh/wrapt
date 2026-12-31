import { parseRef } from '@wrapt/api-client/refs';
import { use, useCallback } from 'react';
import { ShellServicesContext } from '../services-context';
import { FIRST_PARTY_PLUGINS } from './first-party.gen';
import { pluginAvailabilityQuery } from './queries';
import {
  availabilityClient,
  pluginIsOn,
  pluginStateIn,
  usePluginEnabled,
} from './use-plugin-enabled';

// A leaf file like `use-plugin-enabled.ts`: `EntityLink` and `HoverCardHost` import it, so it must
// never reach `services.ts` or `modules/index.ts`.

/**
 * Ref prefixes whose entities live in a removable plugin that is not the module's own manifest
 * plugin: `MET-n` is registered by the Analytics base but its screens, hover card and peek belong
 * to `product-analytics` (PL7); `MD-n` is a Mail message (PL7). `MC-n` belongs to `campaigns`. `AB-n` and `FF-n` belong to `ab-tests` (PL7): its tests and flags
 * are removable. While that plugin is not enabled the ref shows as plain text.
 */
export const REF_PLUGINS: Readonly<Record<string, string>> = {
  MET: 'product-analytics',
  MD: 'mail',
  AB: 'ab-tests',
  FF: 'ab-tests',
  MC: 'campaigns',
};

/**
 * The plugin that owns the entity itself, when it is a removable plugin of its own: the metric
 * catalog belongs to the `analytics` base, so with it off a `MET` ref is plain text even when
 * Product Analytics is enabled (PL7 Analytics).
 */
export const REF_BASE_PLUGINS: Readonly<Record<string, string>> = { MET: 'analytics' };

/**
 * The plugin a ref's screens belong to, when it is one of `REF_PLUGINS`. A build without plugins
 * knows the prefixes of all of them, so that `T-12` in an old text is text and not a dead link.
 */
export function refPlugin(refId: string): string | undefined {
  const parsed = parseRef(refId);
  if (!parsed.ok || parsed.value.type !== 'key') return undefined;
  const { prefix } = parsed.value;
  return (
    REF_PLUGINS[prefix] ??
    (__WRAPT_CORE__ ? FIRST_PARTY_PLUGINS.find((p) => p.prefixes.includes(prefix))?.id : undefined)
  );
}

/** The base plugin that owns the ref's entity, when it is one of `REF_BASE_PLUGINS`. */
export function refBasePlugin(refId: string): string | undefined {
  const parsed = parseRef(refId);
  if (!parsed.ok || parsed.value.type !== 'key') return undefined;
  return REF_BASE_PLUGINS[parsed.value.prefix];
}

/** True when the ref's plugin is known and not enabled (an unknown plugin id reads as enabled). */
export function useRefPluginOff(refId: string): boolean {
  // '' names no plugin: the hook then starts no availability read (a screen without MET refs
  // makes no extra request) and reads as enabled.
  const screens = usePluginEnabled(refPlugin(refId) ?? '');
  const base = usePluginEnabled(refBasePlugin(refId) ?? '');
  return !screens || !base;
}

/**
 * A check for code that opens refs from outside an anchor (the editor's chips): true when the ref
 * belongs to a plugin that is not enabled. It reads the shell's last availability answer from the
 * query cache when a ref is opened, so mounting an editor starts no request (the shell keeps the
 * answer fresh); before the first answer nothing is off.
 */
export function useIsRefPluginOff(): (refId: string) => boolean {
  const modules = use(ShellServicesContext)?.registry.modules;
  return useCallback(
    (refId: string) => {
      const data = availabilityClient().getQueryData(
        pluginAvailabilityQuery(null as never).queryKey,
      );
      return [refPlugin(refId), refBasePlugin(refId)].some(
        (plugin) =>
          plugin !== undefined && !pluginIsOn(pluginStateIn(data, plugin), plugin, modules ?? []),
      );
    },
    [modules],
  );
}
