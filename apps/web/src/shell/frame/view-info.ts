import { useMatches, useRouterState } from '@tanstack/react-router';
import { useNavModel } from '@/shell/nav/use-nav';
import type { NavTab } from '@/shell/nav/model';
import { useInboxCounts } from './use-inbox-counts';
import { missingPluginAt } from '@/shell/plugins/missing';
import { INBOX_TABS } from '@/shell/routes/search-params';
import { useShellServices } from '@/shell/services';

export interface ViewInfo {
  title: string;
  /** An icon name for `iconFor`. */
  icon: string | undefined;
  tabs: readonly NavTab[];
  activeTab: NavTab | undefined;
}

/** Shown where neither a route nor a module owns the path (the router's not-found view). */
const FALLBACK_TITLE = 'Not found';

/**
 * What the view bar, the document title and the route announcement show for the current
 * location: a shell route's `staticData.title`, otherwise the navigation model for module
 * routes (plan 4.5).
 */
export function useViewInfo(): ViewInfo {
  const counts = useInboxCounts();
  const nav = useNavModel();
  const { registry } = useShellServices();
  const pathname = useRouterState({ select: (s) => s.location.pathname });
  const staticData = useMatches({
    select: (matches) => [...matches].reverse().find((m) => m.staticData.title)?.staticData,
  });
  if (staticData?.title) {
    const tabs: readonly NavTab[] = (staticData.tabs ?? []).map((tab) => {
      const id = INBOX_TABS.find((id) => id === tab.id);
      return staticData.title === 'Inbox' && id && counts
        ? {
            ...tab,
            count: counts[id],
            actionable: ['needs_action', 'mentions', 'review'].includes(id) && counts[id] > 0,
          }
        : tab;
    });
    const activeTab =
      tabs.find((t) => t.to === pathname) ?? tabs.find((t) => t.id === staticData.defaultTab);
    return { title: staticData.title, icon: staticData.icon, tabs, activeTab };
  }
  const view = nav.view(pathname);
  if (view) {
    return { title: view.title, icon: view.icon, tabs: view.tabs, activeTab: view.activeTab };
  }
  // An old link to a plugin that is not installed: the page says so, under the plugin's name.
  const missing = missingPluginAt(pathname, registry);
  return {
    title: missing?.name ?? FALLBACK_TITLE,
    icon: undefined,
    tabs: [],
    activeTab: undefined,
  };
}
