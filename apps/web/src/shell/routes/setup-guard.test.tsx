import { QueryClient } from '@tanstack/react-query';
import { describe, expect, it } from 'vitest';
import { createOnboardingGate } from '@/shell/onboarding/state';
import { createSetupGate } from '@/shell/setup/state';
import { renderSetup } from '@/shell/setup/test-support';
import type { ShellServices } from '@/shell/services';
import { createFixtureServices } from '@/test/fixtures/services';
import { setupGuard } from './root';

/** Runs the guard directly and returns what it threw, if anything. */
function run(services: ShellServices, pathname: string): unknown {
  try {
    setupGuard({
      context: { queryClient: new QueryClient(), shell: services },
      location: { pathname },
    });
  } catch (error) {
    return error;
  }
  return undefined;
}

const adminWith = (over: Partial<ShellServices>): ShellServices => ({
  ...createFixtureServices({ role: 'admin' }),
  ...over,
});

describe('the setup guard (ADR-0120)', () => {
  describe('an admin whose setup is pending', () => {
    it.each(['/', '/inbox', '/inbox/review', '/search?q=pricing', '/settings/profile', '/admin'])(
      'is sent from %s to /setup',
      async (url) => {
        const { router } = await renderSetup({ url });
        expect(router.state.location.pathname).toBe('/setup');
      },
    );

    it('is replaced, not pushed: Back does not return to the page they asked for', async () => {
      const { router } = await renderSetup({ url: '/inbox' });
      expect(router.state.location.pathname).toBe('/setup');
      expect(router.history.length).toBe(1);
    });

    it('stays on /setup', async () => {
      const { router } = await renderSetup();
      expect(router.state.location.pathname).toBe('/setup');
    });

    it('is sent back to /setup when navigating inside the app', async () => {
      const { router } = await renderSetup();
      await router.navigate({ to: '/inbox' });
      expect(router.state.location.pathname).toBe('/setup');
    });

    it('goes through once setup is complete', async () => {
      const { router, services } = await renderSetup();
      services.setup?.complete();
      await router.navigate({ to: '/inbox' });
      expect(router.state.location.pathname).toBe('/inbox');
    });

    it('is told to replace the location with /setup', () => {
      expect(run(adminWith({ setup: createSetupGate(true) }), '/inbox')).toMatchObject({
        options: { to: '/setup', replace: true },
      });
    });
  });

  describe('everybody else', () => {
    it('an admin whose setup is not pending is not held', async () => {
      const { router } = await renderSetup({ url: '/inbox', pending: false });
      expect(router.state.location.pathname).toBe('/inbox');
    });

    it.each(['member', 'guest'] as const)(
      'a %s is never held, even if the flag were set',
      async (role) => {
        const { router } = await renderSetup({ url: '/inbox', role });
        expect(router.state.location.pathname).toBe('/inbox');
      },
    );

    it('services without a setup gate never hold anybody', () => {
      expect(run(adminWith({}), '/inbox')).toBeUndefined();
    });

    it('an admin held on the onboarding checklist stays there: no loop between the guards', () => {
      const services = adminWith({
        setup: createSetupGate(true),
        onboarding: createOnboardingGate('pending'),
      });
      expect(run(services, '/welcome')).toBeUndefined();
      expect(run(services, '/inbox')).toBeUndefined();
    });
  });
});
