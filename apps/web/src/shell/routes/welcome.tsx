import { lazyRouteComponent } from '@tanstack/react-router';
import { z } from 'zod';
import { oauthReturnSearch } from './search-params';

/**
 * `/welcome`: the full-screen first-run checklist (ADR-0109). It reads the OAuth return
 * (`oauth`, `reason`, `provider`, `connection`) once and removes it from the URL.
 */
export const welcomeRouteOptions = {
  validateSearch: z.object(oauthReturnSearch),
  component: lazyRouteComponent(() => import('@/shell/onboarding/WelcomePage'), 'WelcomePage'),
  staticData: { title: 'Welcome', icon: 'home' },
};
