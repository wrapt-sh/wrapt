import { lazyRouteComponent } from '@tanstack/react-router';

/**
 * `/plugins/$id/panels/$panel` (PL8-2): one iframe panel of a service plugin. The view bar shows
 * the shell's title; the panel's own title and the plugin host are in the page.
 */
export const pluginPanelRouteOptions = {
  component: lazyRouteComponent(
    () => import('@/shell/plugins/panel/PluginPanelPage'),
    'PluginPanelPage',
  ),
  staticData: { title: 'Plugin panel', icon: 'boards' },
};
