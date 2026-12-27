import { lazyRouteComponent } from '@tanstack/react-router';

/** `/` (Home). Shared by the file route and the test route tree. */
export const homeRouteOptions = {
  component: lazyRouteComponent(() => import('@/shell/home/HomeScreen'), 'HomeScreen'),
  staticData: { title: 'Home', icon: 'home' },
};
