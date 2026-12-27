import { getRouteApi, useRouter } from '@tanstack/react-router';
import { useShellServices } from '@/shell/services';
import { NotAvailableRoute } from '../NotAvailable';
import { PluginPanel } from './PluginPanel';
import { usePluginPanel } from './panels';

const routeApi = getRouteApi('/plugins/$id/panels/$panel');

/**
 * `/plugins/$id/panels/$panel` (PL8-2, D5): one panel of an installed, enabled service plugin,
 * from the availability answer the shell already holds (no request of its own). A plugin that is
 * off, or a panel it does not have, shows "not available", as a module of a disabled plugin does.
 */
export function PluginPanelPage() {
  const { id, panel } = routeApi.useParams();
  const { api, user } = useShellServices();
  const router = useRouter();
  const lookup = usePluginPanel(id, panel);
  if (lookup.status === 'unavailable') return <NotAvailableRoute moduleLabel="Plugin panel" />;
  if (lookup.status === 'loading') {
    return (
      <div role="status" className="px-4 py-6 text-md text-fg-2">
        Loading panel…
      </div>
    );
  }
  return (
    <div className="flex flex-col gap-3 px-4 py-4">
      <h2 className="text-lg font-semibold">{lookup.panel.title}</h2>
      <PluginPanel
        // A new panel is a new frame: nothing of the previous one carries over.
        key={`${lookup.panel.plugin}/${lookup.panel.id}`}
        plugin={lookup.panel.plugin}
        title={lookup.panel.title}
        url={lookup.panel.url}
        api={api}
        onNavigate={(path) => {
          router.history.push(path);
        }}
        {...(user.role === 'admin'
          ? {
              onOpenSettings: () => {
                router.history.push('/admin/plugins');
              },
            }
          : {})}
      />
    </div>
  );
}
