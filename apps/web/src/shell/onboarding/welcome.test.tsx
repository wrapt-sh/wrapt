import { focusManager, onlineManager } from '@tanstack/react-query';
import { act, cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { createFakeLocation, setAppLocation } from '@/boot/location';
import { setDataLayer } from '@/data/current';
import { takeNotifications } from '@/data/notify';
import { handlers } from '@/mocks/handlers';
import {
  currentMockConnections,
  resetMockIntegrations,
  setMockCatalogConfigured,
  setMockConnectionStatus,
  setMockEmailGrant,
} from '@/mocks/integrations';
import { setMockEmailStep } from '@/mocks/onboarding';
import { endMockSession, mockState, resetMockState } from '@/mocks/state';
import { signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { runAxe } from '@/test/axe';
import { PENDING_USER_INDEX, renderOnboarding } from './test-support';
import type { OnboardingView } from './types';

const redirect = vi.hoisted(() => vi.fn<(url: string) => void>());
vi.mock('@/shell/integrations/location', () => ({ assignLocation: redirect }));

const server = setupServer(...handlers);
const requests: { method: string; url: string; body: string }[] = [];

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
  server.events.on('request:start', ({ request }) => {
    void request
      .clone()
      .text()
      .then((body) => {
        requests.push({ method: request.method, url: new URL(request.url).pathname, body });
      });
  });
});
afterAll(() => {
  server.close();
});

let signed: MockSignedIn;
let fakeLocation: ReturnType<typeof createFakeLocation>;
beforeEach(() => {
  sessionStorage.clear();
  resetMockState();
  resetMockIntegrations();
  signed = signInMock(PENDING_USER_INDEX);
  fakeLocation = createFakeLocation('/welcome');
  setAppLocation(fakeLocation);
  requests.length = 0;
  redirect.mockClear();
  takeNotifications();
});
afterEach(() => {
  server.resetHandlers();
  endMockSession();
  setAppLocation(undefined);
  focusManager.setFocused(undefined);
  onlineManager.setOnline(true);
  setDataLayer(undefined);
});

/** Renders the page and waits for the checklist (the steps load after the first paint). */
const open = async (url = '/welcome') => {
  const rendered = await renderOnboarding(url, { api: signed.api, userId: signed.userId });
  await screen.findByRole('heading', { level: 1, name: 'Set up Wrapt' });
  return rendered;
};
const writes = () =>
  requests
    .filter((r) => r.method === 'POST')
    .map((r) => ({ url: r.url, body: r.body === '' ? {} : (JSON.parse(r.body) as unknown) }));
const stepOf = (id: string) => {
  const el = document.querySelector<HTMLElement>(`[data-step="${id}"]`);
  if (!el) throw new Error(`no step ${id}`);
  return within(el);
};
const button = (name: string) => screen.findByRole('button', { name });

/** The person's own connections, made behind the screen (as if done in another tab). */
async function connectGoogle() {
  await signed.api.request('POST', '/api/v1/integrations/connections:connect', {
    body: { provider: 'google', scope_kind: 'user' },
  });
}
async function connectAcme() {
  await signed.api.request('POST', '/api/v1/integrations/connections:connect', {
    body: {
      provider: 'acme',
      scope_kind: 'user',
      config: { base_url: 'https://acme.example' },
      secrets: { token: 'acm_ok_example' },
    },
  });
}

describe('/welcome, the first-run checklist (Priya Rao is pending)', () => {
  it('starts with Google and Acme to do, Continue off and Acme waiting', async () => {
    await open();
    expect(await screen.findByRole('heading', { level: 1, name: 'Set up Wrapt' })).toBeVisible();
    expect(screen.getByText('0 of 2 required steps done')).toBeVisible();
    expect(screen.getAllByText('To do')).toHaveLength(2);
    expect(await button('Connect Google')).toBeEnabled();
    expect(await button('Add your Acme key')).toBeDisabled();
    // The email step waits for Google too.
    expect(screen.getAllByText('Connect Google first.')).toHaveLength(2);
    expect(await button('Continue to Wrapt')).toBeDisabled();
    expect(screen.getByText('Continue unlocks when the required steps are done.')).toBeVisible();
  });

  it('has no axe violations', async () => {
    await open();
    await screen.findByRole('heading', { level: 1, name: 'Set up Wrapt' });
    expect(await runAxe(document.body)).toEqual([]);
  });

  describe('Connect Google', () => {
    it('uses the connect call and leaves for the authorize URL', async () => {
      const user = userEvent.setup();
      await open();
      await user.click(await button('Connect Google'));
      await waitFor(() => {
        expect(redirect).toHaveBeenCalledTimes(1);
      });
      expect(redirect.mock.calls[0]?.[0]).toMatch(
        /^\/settings\/connections\?oauth=connected&provider=google/,
      );
      expect(writes()).toEqual([
        {
          url: '/api/v1/integrations/connections:connect',
          body: { provider: 'google', scope_kind: 'user' },
        },
      ]);
    });

    it('?oauth=connected refreshes the checklist, shows no error and removes the params', async () => {
      const user = userEvent.setup();
      const { router } = await open();
      await user.click(await button('Connect Google'));
      await waitFor(() => {
        expect(redirect).toHaveBeenCalled();
      });
      act(() => {
        router.history.push('/welcome?oauth=connected&provider=google');
      });
      expect(await screen.findByText('Connected as me@acme.example')).toBeVisible();
      await waitFor(() => {
        expect(router.state.location.search).toEqual({});
      });
      expect(router.state.location.pathname).toBe('/welcome');
      expect(screen.getByText('1 of 2 required steps done')).toBeVisible();
      expect(screen.queryByRole('alert')).toBeNull();
      expect(await button('Add your Acme key')).toBeEnabled();
      expect(takeNotifications()).toEqual([]);
    });

    it.each([
      ['access_denied', 'Access was not granted.'],
      ['scope_missing', 'A required permission was not granted.'],
      ['account_mismatch', "That is a different account than this connection's."],
      ['provider_rejected', 'Google rejected the credentials.'],
      ['something_new', 'Google sign-in failed. Try again.'],
    ])(
      '?oauth=failed&reason=%s shows the reason under the step and removes the params',
      async (reason, text) => {
        const { router } = await open(`/welcome?oauth=failed&reason=${reason}&provider=google`);
        const note = await stepOf('google').findByRole('alert');
        expect(note).toHaveTextContent(text);
        await waitFor(() => {
          expect(router.state.location.search).toEqual({});
        });
        // The note stays after the params are gone, and there is no toast.
        expect(stepOf('google').getByRole('alert')).toHaveTextContent(text);
        expect(takeNotifications()).toEqual([]);
        expect(await button('Connect Google')).toBeEnabled();
      },
    );

    it('removes the params with a replace, not a new history entry', async () => {
      const { router } = await open('/welcome?oauth=failed&reason=access_denied&provider=google');
      await waitFor(() => {
        expect(router.state.location.search).toEqual({});
      });
      expect(router.history.length).toBe(1);
    });

    it('clears the note when the person tries again', async () => {
      const user = userEvent.setup();
      await open('/welcome?oauth=failed&reason=access_denied&provider=google');
      await stepOf('google').findByRole('alert');
      await user.click(await button('Connect Google'));
      await waitFor(() => {
        expect(stepOf('google').queryByRole('alert')).toBeNull();
      });
    });

    it('offers Reconnect Google when the connection needs reconnect', async () => {
      const user = userEvent.setup();
      await connectGoogle();
      const mine = currentMockConnections().find(
        (c) => c.provider === 'google' && c.owner?.id === signed.userId,
      );
      if (!mine) throw new Error('no google connection');
      setMockConnectionStatus(mine.id, 'needs_reauth');
      await open();
      expect(await stepOf('google').findByText('Needs reconnect')).toBeVisible();
      requests.length = 0;
      await user.click(await button('Reconnect Google'));
      await waitFor(() => {
        expect(redirect).toHaveBeenCalledTimes(1);
      });
      expect(writes()).toEqual([
        { url: `/api/v1/integrations/connections/${mine.id}:connect`, body: {} },
      ]);
    });
  });

  describe('the Acme key', () => {
    it('opens the Connect Acme dialog, connects, and the step turns Connected', async () => {
      const user = userEvent.setup();
      await connectGoogle();
      await open();
      await user.click(await button('Add your Acme key'));
      const dialog = await screen.findByRole('dialog', { name: 'Connect Acme' });
      await user.type(within(dialog).getByLabelText(/^Base URL/), 'https://acme.example');
      await user.type(within(dialog).getByLabelText(/^Token/), 'acm_ok_example');
      requests.length = 0;
      await user.click(within(dialog).getByRole('button', { name: 'Connect' }));
      await waitFor(() => {
        expect(screen.queryByRole('dialog', { name: 'Connect Acme' })).toBeNull();
      });
      expect(writes()).toEqual([
        {
          url: '/api/v1/integrations/connections:connect',
          body: {
            provider: 'acme',
            scope_kind: 'user',
            config: { base_url: 'https://acme.example' },
            secrets: { token: 'acm_ok_example' },
          },
        },
      ]);
      expect(await screen.findByText(/^Connected as Acme/)).toBeVisible();
      expect(screen.getByText('2 of 2 required steps done')).toBeVisible();
      expect(await button('Continue to Wrapt')).toBeEnabled();
    });

    it('cancelling the dialog leaves the step to do', async () => {
      const user = userEvent.setup();
      await connectGoogle();
      await open();
      await user.click(await button('Add your Acme key'));
      const dialog = await screen.findByRole('dialog', { name: 'Connect Acme' });
      await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
      await waitFor(() => {
        expect(screen.queryByRole('dialog')).toBeNull();
      });
      expect(stepOf('acme').getByText('To do')).toBeVisible();
    });
  });

  describe('Google is not available here', () => {
    it('lets the person finish Acme and continue', async () => {
      const user = userEvent.setup();
      setMockCatalogConfigured('google', false);
      await open();
      expect(await stepOf('google').findByText('Not available here')).toBeVisible();
      expect(stepOf('google').queryByRole('button')).toBeNull();
      expect(screen.getByText('0 of 1 required steps done')).toBeVisible();
      await user.click(await button('Add your Acme key'));
      const dialog = await screen.findByRole('dialog', { name: 'Connect Acme' });
      await user.type(within(dialog).getByLabelText(/^Base URL/), 'https://acme.example');
      await user.type(within(dialog).getByLabelText(/^Token/), 'acm_ok_example');
      await user.click(within(dialog).getByRole('button', { name: 'Connect' }));
      expect(await screen.findByText('1 of 1 required steps done')).toBeVisible();
      expect(await button('Continue to Wrapt')).toBeEnabled();
    });
  });

  describe('Granola', () => {
    it('Done and Done, undo post :tick', async () => {
      const user = userEvent.setup();
      await open();
      expect(await stepOf('granola').findByText('Optional')).toBeVisible();
      await user.click(await button('Done'));
      expect(await button('Done, undo')).toBeVisible();
      await user.click(await button('Done, undo'));
      expect(await button('Done')).toBeVisible();
      expect(writes()).toEqual([
        { url: '/api/v1/onboarding/steps/granola:tick', body: { done: true } },
        { url: '/api/v1/onboarding/steps/granola:tick', body: { done: false } },
      ]);
      // The optional step never counts toward the required steps.
      expect(screen.getByText('0 of 2 required steps done')).toBeVisible();
    });
  });

  describe('the optional email step (OB4)', () => {
    it('is listed after Google, optional, and never counts toward the required steps', async () => {
      await open();
      const mail = stepOf('email');
      expect(await mail.findByText('Optional')).toBeVisible();
      expect(screen.getByText('0 of 2 required steps done')).toBeVisible();
      expect(mail.getByRole('button', { name: 'Enable email' })).toBeDisabled();
    });

    it('is not shown when the server does not list it', async () => {
      setMockEmailStep(false);
      await open();
      await stepOf('granola').findByText('Optional');
      expect(document.querySelector('[data-step="email"]')).toBeNull();
    });

    it('Enable email starts the Google connect with features and return_to /welcome', async () => {
      const user = userEvent.setup();
      await connectGoogle();
      await open();
      await stepOf('google').findByText('Connected as me@acme.example');
      requests.length = 0;
      await user.click(stepOf('email').getByRole('button', { name: 'Enable email' }));
      await waitFor(() => {
        expect(redirect).toHaveBeenCalledTimes(1);
      });
      const [only] = writes();
      expect(only?.body).toEqual({ features: ['email'], return_to: '/welcome' });
    });

    it('Skip is client-side: no request, and it is remembered for the session', async () => {
      const user = userEvent.setup();
      await connectGoogle();
      await open();
      await stepOf('google').findByText('Connected as me@acme.example');
      requests.length = 0;
      await user.click(stepOf('email').getByRole('button', { name: 'Skip' }));
      expect(stepOf('email').getByText('Skipped')).toBeVisible();
      expect(writes()).toEqual([]);
      cleanup();
      await open();
      expect(await stepOf('email').findByText('Skipped')).toBeVisible();
    });

    it('is done when the connection holds gmail.send, and Continue works without it', async () => {
      setMockEmailGrant(signed.userId, true);
      await connectGoogle();
      await connectAcme();
      await open();
      expect(await stepOf('email').findByText('Enabled')).toBeVisible();
      expect(screen.getByRole('button', { name: 'Continue to Wrapt' })).toBeEnabled();
    });

    it('does not gate Continue while it is still to do', async () => {
      setMockEmailGrant(signed.userId, false);
      await connectGoogle();
      await connectAcme();
      await open();
      await stepOf('email').findByText('Optional');
      expect(screen.getByRole('button', { name: 'Continue to Wrapt' })).toBeEnabled();
    });
  });

  describe('the optional GitHub step', () => {
    it('is listed after Granola with the Optional tag when the server lists it', async () => {
      await open();
      const ids = [...document.querySelectorAll('[data-step]')].map((el) =>
        el.getAttribute('data-step'),
      );
      expect(ids).toEqual(['google', 'email', 'acme', 'granola', 'github']);
      expect(await stepOf('github').findByText('Optional')).toBeVisible();
      expect(await button('Connect GitHub')).toBeEnabled();
      // Optional: it never counts toward the required steps.
      expect(screen.getByText('0 of 2 required steps done')).toBeVisible();
    });

    it('is not shown when the server does not list it', async () => {
      setMockCatalogConfigured('github_user', false);
      await open();
      await stepOf('granola').findByText('Optional');
      expect(document.querySelector('[data-step="github"]')).toBeNull();
      expect(screen.queryByRole('button', { name: 'Connect GitHub' })).toBeNull();
    });

    it('Connect GitHub sends provider github_user, leaves for the authorize URL and never ticks', async () => {
      const user = userEvent.setup();
      await open();
      requests.length = 0;
      await user.click(await button('Connect GitHub'));
      await waitFor(() => {
        expect(redirect).toHaveBeenCalledTimes(1);
      });
      expect(redirect.mock.calls[0]?.[0]).toMatch(
        /^\/settings\/connections\?oauth=connected&provider=github_user/,
      );
      expect(writes()).toEqual([
        {
          url: '/api/v1/integrations/connections:connect',
          body: { provider: 'github_user', scope_kind: 'user' },
        },
      ]);
    });

    it('?oauth=connected&provider=github_user turns the step Connected as the login', async () => {
      const user = userEvent.setup();
      const { router } = await open();
      await user.click(await button('Connect GitHub'));
      await waitFor(() => {
        expect(redirect).toHaveBeenCalled();
      });
      act(() => {
        router.history.push('/welcome?oauth=connected&provider=github_user');
      });
      expect(await stepOf('github').findByText('Connected as priya-rao-example')).toBeVisible();
      await waitFor(() => {
        expect(router.state.location.search).toEqual({});
      });
      expect(stepOf('github').queryByRole('button')).toBeNull();
      expect(takeNotifications()).toEqual([]);
    });

    it.each([
      ['access_denied', 'Access was not granted.'],
      ['oauth_failed', 'GitHub sign-in failed. Try again.'],
      ['account_mismatch', "That is a different account than this connection's."],
    ])(
      '?oauth=failed&provider=github_user&reason=%s shows the reason under the GitHub step',
      async (reason, text) => {
        const { router } = await open(
          `/welcome?oauth=failed&reason=${reason}&provider=github_user`,
        );
        expect(await stepOf('github').findByRole('alert')).toHaveTextContent(text);
        await waitFor(() => {
          expect(router.state.location.search).toEqual({});
        });
        expect(stepOf('github').getByRole('alert')).toHaveTextContent(text);
        expect(stepOf('google').queryByRole('alert')).toBeNull();
        expect(takeNotifications()).toEqual([]);
        expect(await button('Connect GitHub')).toBeEnabled();
      },
    );

    it('does not block Continue, whatever state the step is in', async () => {
      const user = userEvent.setup();
      await connectGoogle();
      await connectAcme();
      await open('/welcome?oauth=failed&reason=access_denied&provider=github_user');
      await stepOf('github').findByRole('alert');
      expect(await button('Continue to Wrapt')).toBeEnabled();
      requests.length = 0;
      await user.click(await button('Continue to Wrapt'));
      await waitFor(() => {
        expect(fakeLocation.navigations).toEqual([{ kind: 'replace', url: '/' }]);
      });
      expect(writes()).toEqual([{ url: '/api/v1/onboarding:complete', body: {} }]);
    });

    it('has no axe violations with the failure note under the step', async () => {
      await open('/welcome?oauth=failed&reason=access_denied&provider=github_user');
      await stepOf('github').findByRole('alert');
      expect(await runAxe(document.body)).toEqual([]);
    });
  });

  describe('live status', () => {
    it('re-reads when the window regains focus', async () => {
      await open();
      await button('Done');
      await signed.api.request('POST', '/api/v1/onboarding/steps/{id}:tick', {
        pathParams: { id: 'granola' },
        body: { done: true },
      });
      act(() => {
        focusManager.setFocused(false);
        focusManager.setFocused(true);
      });
      expect(await button('Done, undo')).toBeVisible();
    });

    it('leaves for the app when the server says onboarding is done (another tab)', async () => {
      const { services } = await open();
      await button('Continue to Wrapt');
      const person = mockState.onboarding.people[signed.userId];
      if (!person) throw new Error('no onboarding person');
      person.state = 'done';
      act(() => {
        focusManager.setFocused(false);
        focusManager.setFocused(true);
      });
      await waitFor(() => {
        expect(fakeLocation.navigations).toEqual([{ kind: 'replace', url: '/' }]);
      });
      expect(services.onboarding?.isPending()).toBe(false);
    });
  });

  describe('Continue to Wrapt', () => {
    it('posts :complete, clears the pending flag and reloads to / through the location adapter', async () => {
      const user = userEvent.setup();
      await connectGoogle();
      await connectAcme();
      const { services } = await open();
      // The gate is on: the mock server refuses calls outside the allow-list.
      await expect(signed.api.listSessions()).rejects.toMatchObject({
        code: 'onboarding_required',
      });
      requests.length = 0;
      await user.click(await button('Continue to Wrapt'));
      await waitFor(() => {
        expect(fakeLocation.navigations).toEqual([{ kind: 'replace', url: '/' }]);
      });
      expect(writes()).toEqual([{ url: '/api/v1/onboarding:complete', body: {} }]);
      expect(services.onboarding?.isPending()).toBe(false);
      // The gate is lifted.
      await expect(signed.api.listSessions()).resolves.toHaveProperty('items');
    });

    it('on a 409 re-reads and shows the missing steps, and does not leave', async () => {
      const user = userEvent.setup();
      const stale: OnboardingView = {
        state: 'pending',
        required: true,
        can_complete: true,
        steps: [
          {
            id: 'google',
            title: 'Connect Google',
            required: true,
            status: 'todo',
            account: null,
            connection_id: null,
            reason: null,
            owner: 'core',
            policy: 'required',
            kind: 'connection',
            provider: 'google',
            description: null,
          },
          {
            id: 'acme',
            title: 'Add your personal Acme key',
            required: true,
            status: 'todo',
            account: null,
            connection_id: null,
            reason: null,
            owner: 'core',
            policy: 'required',
            kind: 'connection',
            provider: 'acme',
            description: null,
          },
        ],
      };
      // Only the first read is out of date: a step was disconnected since.
      server.use(http.get('/api/v1/onboarding', () => HttpResponse.json(stale), { once: true }));
      const { services } = await open();
      await user.click(await button('Continue to Wrapt'));
      expect(
        await screen.findByText(
          'Finish the required steps first: Connect Google, Add your personal Acme key.',
        ),
      ).toBeVisible();
      await waitFor(() => {
        expect(screen.getByRole('button', { name: 'Continue to Wrapt' })).toBeDisabled();
      });
      expect(fakeLocation.navigations).toEqual([]);
      expect(services.onboarding?.isPending()).toBe(true);
    });
  });
});
