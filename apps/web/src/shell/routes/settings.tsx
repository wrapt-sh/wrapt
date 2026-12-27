import { lazyRouteComponent } from '@tanstack/react-router';
import { SettingsLayout } from '@/shell/settings/SettingsLayout';
import { throwReplaceRedirect } from './control-flow';
import { oauthReturnSearch } from './search-params';
import { z } from 'zod';

/** `/settings`: the layout with the section list; its children are the index and `$section`. */
export const settingsRouteOptions = {
  component: SettingsLayout,
  staticData: { title: 'Settings', icon: 'settings' },
};

/** `/settings/`: goes to Profile. */
export const settingsIndexRouteOptions = {
  // The search (`peek`) goes along.
  beforeLoad: ({ search }: { search: Record<string, unknown> }) => {
    throwReplaceRedirect({ to: '/settings/$section', params: { section: 'profile' }, search });
  },
};

/** `/settings/$section`: unknown sections show the not-found state inside the layout. */
export const settingsSectionRouteOptions = {
  validateSearch: z.object(oauthReturnSearch),
  // The sections pull dialogs, selects and tables: a lazy chunk keeps them out of the entry.
  component: lazyRouteComponent(
    () => import('@/shell/settings/SettingsSection'),
    'SettingsSection',
  ),
};
