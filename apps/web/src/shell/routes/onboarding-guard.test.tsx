import { QueryClient } from '@tanstack/react-query';
import { describe, expect, it } from 'vitest';
import { createOnboardingGate } from '@/shell/onboarding/state';
import type { OnboardingState } from '@/shell/onboarding/types';
import type { ShellServices } from '@/shell/services';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';
import { onboardingGuard } from './root';

/** Fixture services whose onboarding gate starts in `state` (a guest's is `not_required`). */
function servicesIn(state: OnboardingState | undefined, role: 'member' | 'guest' = 'member') {
  const base = createFixtureServices({ role });
  return state === undefined
    ? base
    : ({ ...base, onboarding: createOnboardingGate(state) } satisfies ShellServices);
}

describe('the onboarding guard (ADR-0109)', () => {
  describe('a pending person', () => {
    it.each(['/', '/inbox', '/inbox/review', '/search?q=pricing', '/settings/profile', '/admin'])(
      'is sent from %s to /welcome',
      async (url) => {
        const { router } = await renderApp(url, { services: servicesIn('pending') });
        expect(router.state.location.pathname).toBe('/welcome');
      },
    );

    it('is replaced, not pushed: Back does not return to the page they asked for', async () => {
      const { router } = await renderApp('/inbox', { services: servicesIn('pending') });
      expect(router.state.location.pathname).toBe('/welcome');
      expect(router.history.length).toBe(1);
    });

    it('keeps the OAuth return params on the way to /welcome', () => {
      // The guard is asked directly: once /welcome renders, the page removes the params itself.
      const search = { oauth: 'failed', reason: 'access_denied', provider: 'google' };
      let thrown: unknown;
      try {
        onboardingGuard({
          context: { queryClient: new QueryClient(), shell: servicesIn('pending') },
          location: { pathname: '/inbox', search },
        });
      } catch (error) {
        thrown = error;
      }
      expect(thrown).toMatchObject({
        options: { to: '/welcome', search, replace: true },
      });
    });

    it('stays on /welcome', async () => {
      const { router } = await renderApp('/welcome', { services: servicesIn('pending') });
      expect(router.state.location.pathname).toBe('/welcome');
    });

    it('is sent back to /welcome when navigating inside the app', async () => {
      const { router } = await renderApp('/welcome', { services: servicesIn('pending') });
      await router.navigate({ to: '/inbox' });
      expect(router.state.location.pathname).toBe('/welcome');
    });

    it('goes through once onboarding is completed', async () => {
      const services = servicesIn('pending');
      const { router } = await renderApp('/welcome', { services });
      services.onboarding?.complete();
      await router.navigate({ to: '/inbox' });
      expect(router.state.location.pathname).toBe('/inbox');
    });
  });

  describe.each<[string, OnboardingState | undefined, 'member' | 'guest']>([
    ['done', 'done', 'member'],
    ['not_required (bootstrap admin)', 'not_required', 'member'],
    ['an old server without the onboarding block', undefined, 'member'],
    ['a guest (not_required)', 'not_required', 'guest'],
  ])('a person whose state is %s', (_name, state, role) => {
    it('is never sent to /welcome', async () => {
      const { router } = await renderApp('/inbox', { services: servicesIn(state, role) });
      expect(router.state.location.pathname).toBe('/inbox');
    });

    it('is sent from /welcome to /', async () => {
      const { router } = await renderApp('/welcome', { services: servicesIn(state, role) });
      expect(router.state.location.pathname).toBe('/');
    });

    it('is sent from /welcome to /, and the OAuth params are not carried', async () => {
      const { router } = await renderApp('/welcome?oauth=connected&provider=google', {
        services: servicesIn(state, role),
      });
      expect(router.state.location.href).toBe('/');
    });
  });
});
