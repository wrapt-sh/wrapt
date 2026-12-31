import type { FirstPartyPlugin } from '../plugins/first-party';
import { NotAvailableRoute, NotInstalledRoute } from '../plugins/NotAvailable';
import { usePluginAnswer } from '../plugins/use-plugin-states';
import { PluginNotLoadedRoute } from './PluginNotLoaded';

/**
 * The place of one of our plugins whose screens this page does not have. The server says why: it is
 * not installed, it is switched off, or it was added after the page was opened.
 */
export function MissingPlugin({ plugin }: { plugin: FirstPartyPlugin }) {
  const { states, asked } = usePluginAnswer();
  const { id, name } = plugin;
  const state = states.get(id);
  if (state === 'enabled')
    return (
      <PluginNotLoadedRoute
        problem={{ plugin: { id, name, version: '' }, kind: 'added', detail: '', entry: '' }}
      />
    );
  if (state !== undefined) return <NotAvailableRoute moduleLabel={name} />;
  return asked ? <NotInstalledRoute pluginName={name} /> : null;
}
