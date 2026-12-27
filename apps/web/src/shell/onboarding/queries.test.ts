import { describe, expect, it } from 'vitest';
import { createStubApi } from '@/data/api';
import { ONBOARDING_POLL_MS, onboardingQuery } from './queries';

describe('onboardingQuery', () => {
  const query = onboardingQuery(createStubApi());

  it('is polled every 4 seconds while the tab is visible', () => {
    expect(ONBOARDING_POLL_MS).toBe(4_000);
    expect(query.refetchInterval).toBe(4_000);
    expect(query.refetchIntervalInBackground).toBe(false);
  });

  it('always re-reads when the window regains focus', () => {
    expect(query.refetchOnWindowFocus).toBe('always');
    expect(query.staleTime).toBe(0);
  });

  it('has the shell aux key', () => {
    expect(query.queryKey).toEqual(['shell', 'aux', 'onboarding']);
  });
});
