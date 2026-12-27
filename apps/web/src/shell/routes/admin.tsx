import { lazyRouteComponent } from '@tanstack/react-router';
import { AdminLayout } from '@/shell/admin/AdminLayout';
import { throwReplaceRedirect } from './control-flow';
import { adminSearchSchema } from './search-params';

/** `/admin`: admins only (the layout shows the no-access state to anyone else). */
export const adminRouteOptions = {
  component: AdminLayout,
  staticData: { title: 'Admin', icon: 'admin' },
};

/**
 * `/admin/`: goes to Projects, the menu's first item in every kind of Wrapt (admin-menu-groups plan
 * D1), for admins; others stay and see the no-access state.
 */
export const adminIndexRouteOptions = {
  beforeLoad: ({
    context,
    search,
  }: {
    context: { shell: { user: { role: string } } };
    search: Record<string, unknown>;
  }) => {
    if (context.shell.user.role !== 'admin') return;
    throwReplaceRedirect({ to: '/admin/$section', params: { section: 'projects' }, search });
  },
};

/** `/admin/$section`. */
export const adminSectionRouteOptions = {
  validateSearch: adminSearchSchema,
  component: lazyRouteComponent(() => import('@/shell/admin/AdminSection'), 'AdminSection'),
};
