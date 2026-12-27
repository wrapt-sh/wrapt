import { lazyRouteComponent } from '@tanstack/react-router';

/**
 * `/setup`: setup for the signed-in admin (ADR-0120), outside the project and
 * onboarding guards. The root guard sends an admin whose setup is pending here from every route.
 */
export const setupRouteOptions = {
  component: lazyRouteComponent(() => import('@/shell/setup/SetupPage'), 'SetupPage'),
  staticData: { title: 'Set up', icon: 'home' },
};
