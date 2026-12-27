import { auxQueryOptions } from '@/data/bound-queries';
import type { PlatformApi } from '@/data/api';
import { fetchOnboarding } from './api';
import type { OnboardingView } from './types';

/** The checklist is re-read this often while the tab is visible, and when the window regains focus. */
export const ONBOARDING_POLL_MS = 4_000;

/** Key: `['shell','aux','onboarding']`. */
export const onboardingQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<OnboardingView>({
    module: 'shell',
    name: 'onboarding',
    fetch: (signal) => fetchOnboarding(api, signal),
  }),
  // The person comes back from Google or Granola in another tab: always re-read, never reuse.
  staleTime: 0,
  refetchInterval: ONBOARDING_POLL_MS,
  refetchIntervalInBackground: false,
  refetchOnWindowFocus: 'always' as const,
});
