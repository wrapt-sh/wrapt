import { useEffect, useRef } from 'react';
import { FIRST_PARTY_PLUGINS } from '../plugins/first-party.gen';
import { pluginOf, usePluginStates, type PluginStates } from '../plugins/use-plugin-states';
import { useShellServices } from '../services';
import { versionStore } from '../system/version-store';
import { pluginsWithScreens } from './installed';

/** Whether this build has the code of a plugin that it does not show (Mail has no module). */
const inBuild = (id: string) => !__WRAPT_CORE__ && FIRST_PARTY_PLUGINS.some((p) => p.id === id);

/**
 * Notices a plugin that was installed or switched on after this page was opened. The menu and the
 * routes are made when a page starts, so the page offers to load again, as for a new version.
 */
export function useAddedPlugins(): void {
  const { api, registry } = useShellServices();
  const states = usePluginStates();
  const first = useRef<PluginStates>(undefined);
  useEffect(() => {
    if (states.size === 0) return;
    const before = (first.current ??= states);
    const added = [...states].filter(
      ([id, state]) =>
        state === 'enabled' &&
        before.get(id) !== 'enabled' &&
        !inBuild(id) &&
        !registry.modules.some((module) => pluginOf(module) === id),
    );
    if (added.length === 0) return;
    // Only the start data says which plugins have screens. Without an answer nothing is lost: the
    // place of the plugin says the same.
    const asked = new AbortController();
    api.getBootstrap(asked.signal).then(
      (bootstrap) => {
        const withScreens = pluginsWithScreens(bootstrap);
        if (!asked.signal.aborted && added.some(([id]) => withScreens.some((p) => p.id === id)))
          versionStore.getState().pluginAdded();
      },
      () => undefined,
    );
    return () => {
      asked.abort();
    };
  }, [api, states, registry]);
}
