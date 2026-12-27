import { screen, waitFor } from '@testing-library/react';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { setDataLayer } from '@/data/current';
import { takeNotifications } from '@/data/notify';
import { handlers } from '@/mocks/handlers';
import { resetMockIntegrations } from '@/mocks/integrations';
import { endMockSession, resetMockState } from '@/mocks/state';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { mailReturnFailure } from './OAuthFailureNotice';

/*
 * A failed consent comes back to the page it started from (ADR-0015, amendment of 2026-12-17).
 * The mail return screens only reopen the kept draft, so the frame says why; the screens that read
 * the return themselves (Settings → Connections, Move, Admin → Runners, the checklist, setup)
 * are left alone, so the person never gets two toasts.
 */

describe('mailReturnFailure', () => {
  it.each([
    [
      '/crm/people/P-12?oauth=failed&reason=access_denied&provider=google',
      'access_denied',
      '/crm/people/P-12',
    ],
    [
      '/campaigns/MC-4?tab=partners&partner=p-2&oauth=failed&reason=scope_missing&provider=google#mail',
      'scope_missing',
      '/campaigns/MC-4?tab=partners&partner=p-2#mail',
    ],
    [
      '/inbox/review?item=PC-4&oauth=failed&reason=oauth_failed&provider=google',
      'oauth_failed',
      '/inbox/review?item=PC-4',
    ],
    ['/r/PC-4?oauth=failed&reason=access_denied&provider=google', 'access_denied', '/r/PC-4'],
    ['/review?oauth=failed&reason=access_denied&provider=google', 'access_denied', '/review'],
  ])('reads %s and leaves the page without the return params', (href, reason, rest) => {
    expect(mailReturnFailure(href)).toEqual({ reason, provider: 'google', rest });
  });

  it.each([
    // The screens that say it themselves.
    '/settings/connections?oauth=failed&reason=access_denied&provider=google',
    '/admin/integrations?oauth=failed&reason=access_denied&provider=github',
    '/settings/move?oauth=failed&reason=access_denied&provider=digitalocean',
    '/setup?oauth=failed&reason=access_denied&provider=digitalocean',
    '/admin/runners?oauth=failed&reason=access_denied&provider=digitalocean',
    '/welcome?oauth=failed&reason=access_denied&provider=google',
    // Near misses of a prefix, and a success.
    '/reviewer?oauth=failed&reason=access_denied',
    '/inbox/reviews?oauth=failed&reason=access_denied',
    '/crm?oauth=failed&reason=access_denied',
    '/crm/people/P-12?oauth=connected&provider=google&email=enabled',
    '/crm/people/P-12',
  ])('leaves %s alone', (href) => {
    expect(mailReturnFailure(href)).toBeNull();
  });
});

const server = setupServer(...handlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});

let signed: MockSignedIn;
beforeEach(() => {
  resetMockState();
  resetMockIntegrations();
  signed = signInMock(0);
  takeNotifications();
});
afterEach(() => {
  server.resetHandlers();
  endMockSession();
  setDataLayer(undefined);
});

describe('the frame on a mail return screen', () => {
  it('says why the Google sign-in failed and takes the params out of the address', async () => {
    const { router } = await renderShell(
      '/inbox/review?oauth=failed&reason=access_denied&provider=google',
      { api: signed.api, role: 'member', userId: signed.userId },
    );
    expect(await screen.findByText('Access was not granted.')).toBeVisible();
    await waitFor(() => {
      expect(router.state.location.href).toBe('/inbox/review');
    });
    expect(screen.getAllByText('Access was not granted.')).toHaveLength(1);
  });

  it('names the provider from the catalog', async () => {
    await renderShell('/inbox/review?oauth=failed&reason=oauth_failed&provider=google', {
      api: signed.api,
      role: 'member',
      userId: signed.userId,
    });
    expect(await screen.findByText('Google Calendar sign-in failed. Try again.')).toBeVisible();
  });

  it('keeps the outcome through the /r/ short link to the review queue', async () => {
    const { router } = await renderShell(
      '/r/PC-4?oauth=failed&reason=access_denied&provider=google',
      { api: signed.api, role: 'member', userId: signed.userId },
    );
    expect(await screen.findByText('Access was not granted.')).toBeVisible();
    await waitFor(() => {
      expect(router.state.location.href).toBe('/inbox/review?item=PC-4');
    });
  });

  it('leaves Settings → Connections to say it once itself', async () => {
    await renderShell('/settings/connections?oauth=failed&reason=access_denied&provider=google', {
      api: signed.api,
      role: 'member',
      userId: signed.userId,
    });
    expect(await screen.findByText('Access was not granted.')).toBeVisible();
    expect(screen.getAllByText('Access was not granted.')).toHaveLength(1);
  });
});
