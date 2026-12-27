import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { createFakeLocation } from '@/boot/location';
import { runAxe } from '@/test/axe';
import { baseOptions, fakePublicApi, type FakeRoutes } from './fixtures';
import { MagicLinkConfirmPage } from './MagicLinkConfirmPage';

function setup(hash = '#token=wpm_example', routes: FakeRoutes = {}) {
  const { api, calls } = fakePublicApi({
    'GET /auth/options': { data: baseOptions },
    ...routes,
  });
  const location = createFakeLocation(`/login/magic${hash}`);
  const replaceUrl = vi.fn();
  const view = render(
    <MagicLinkConfirmPage api={api} location={location} replaceUrl={replaceUrl} />,
  );
  return { calls, location, replaceUrl, ...view };
}

const confirm = (calls: { key: string }[]) =>
  calls.filter((c) => c.key === 'POST /auth/magic-link/confirm');

async function finish() {
  await userEvent.click(await screen.findByRole('button', { name: 'Sign in' }));
}

describe('MagicLinkConfirmPage', () => {
  it('reads the token, takes it out of the address and never posts on load', async () => {
    const { calls, replaceUrl } = setup();
    expect(await screen.findByRole('heading', { name: 'Finish signing in to Acme' })).toBeVisible();
    expect(replaceUrl).toHaveBeenCalledWith('/login/magic');
    expect(screen.getByText(/did not sign you in yet/)).toBeVisible();
    expect(confirm(calls)).toEqual([]);
  });

  it('posts the token once, on the button, and follows the redirect', async () => {
    const { calls, location } = setup('#token=wpm_example', {
      'POST /auth/magic-link/confirm': { data: { redirect: '/boards' } },
    });
    await finish();
    await waitFor(() => {
      expect(location.navigations).toEqual([{ kind: 'assign', url: '/boards' }]);
    });
    expect(confirm(calls)).toEqual([
      { key: 'POST /auth/magic-link/confirm', body: { token: 'wpm_example' } },
    ]);
  });

  it('says so when the link carries no token, and offers a new link', async () => {
    const { calls, location } = setup('');
    expect(await screen.findByRole('heading', { name: 'This link is incomplete' })).toBeVisible();
    expect(confirm(calls)).toEqual([]);
    await userEvent.click(screen.getByRole('button', { name: 'Email me a new link' }));
    expect(location.navigations).toEqual([{ kind: 'assign', url: '/login?link=1' }]);
  });

  it('shows the expired-or-used page on invalid_or_expired', async () => {
    const { location } = setup('#token=old', {
      'POST /auth/magic-link/confirm': { status: 400, body: { error: 'invalid_or_expired' } },
    });
    await finish();
    expect(
      await screen.findByRole('heading', { name: 'This link has expired or was already used' }),
    ).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Email me a new link' }));
    expect(location.navigations).toEqual([{ kind: 'assign', url: '/login?link=1' }]);
  });

  it('explains the wrong browser, and says nothing was used up', async () => {
    const { location } = setup('#token=other', {
      'POST /auth/magic-link/confirm': { status: 403, body: { error: 'wrong_browser' } },
    });
    await finish();
    expect(
      await screen.findByRole('heading', {
        name: 'Open the link in the browser where you asked for it',
      }),
    ).toBeVisible();
    expect(screen.getByText(/Nothing was used up/)).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Email me a link here' }));
    expect(location.navigations).toEqual([{ kind: 'assign', url: '/login?link=1' }]);
  });

  it('keeps the page and shows the wait when throttled', async () => {
    setup('#token=wpm_example', {
      'POST /auth/magic-link/confirm': {
        status: 429,
        body: { error: 'try_again_later' },
        headers: { 'Retry-After': '120' },
      },
    });
    await finish();
    expect(await screen.findByRole('alert')).toHaveTextContent('Try again in 2 minutes.');
    expect(screen.getByRole('button', { name: 'Sign in' })).toBeEnabled();
  });

  it('keeps the page when the server cannot be reached', async () => {
    setup('#token=wpm_example', {
      'POST /auth/magic-link/confirm': { status: 503, body: { error: 'unavailable' } },
    });
    await finish();
    expect(await screen.findByRole('alert')).toHaveTextContent('Something went wrong. Try again.');
    expect(screen.getByRole('button', { name: 'Sign in' })).toBeEnabled();
  });

  it('has no axe violations on the confirm page and on a failure', async () => {
    const view = setup('#token=old', {
      'POST /auth/magic-link/confirm': { status: 400, body: { error: 'invalid_or_expired' } },
    });
    await screen.findByRole('button', { name: 'Sign in' });
    expect(await runAxe(view.container)).toEqual([]);
    await finish();
    await screen.findByRole('heading', { name: 'This link has expired or was already used' });
    expect(await runAxe(view.container)).toEqual([]);
  });
});

const PENDING_OPTIONS = {
  status: 403,
  body: {
    type: '/problems/onboarding_required',
    title: 'Onboarding required',
    status: 403,
    code: 'onboarding_required',
  },
} as const;
const STEP_UP_PATH = '/auth/login?step_up=1&return=%2Fwelcome';

describe('MagicLinkConfirmPage for a person whose onboarding is pending', () => {
  const requested = (calls: { key: string }[]) => calls.map((c) => c.key);

  it('sends the incomplete-link page to the step-up page', async () => {
    const { calls, location } = setup('', { 'GET /auth/options': PENDING_OPTIONS });
    expect(await screen.findByRole('heading', { name: 'This link is incomplete' })).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Email me a new link' }));
    expect(location.navigations).toEqual([{ kind: 'assign', url: STEP_UP_PATH }]);
    expect(requested(calls)).toEqual(['GET /auth/options']);
  });

  it('sends the expired page to the step-up page', async () => {
    const { calls, location } = setup('#token=old', {
      'GET /auth/options': PENDING_OPTIONS,
      'POST /auth/magic-link/confirm': { status: 400, body: { error: 'invalid_or_expired' } },
    });
    await finish();
    await screen.findByRole('heading', { name: 'This link has expired or was already used' });
    await userEvent.click(screen.getByRole('button', { name: 'Email me a new link' }));
    expect(location.navigations).toEqual([{ kind: 'assign', url: STEP_UP_PATH }]);
    expect(requested(calls)).toEqual(['GET /auth/options', 'POST /auth/magic-link/confirm']);
  });

  it('sends the wrong-browser page to the step-up page', async () => {
    const { location } = setup('#token=other', {
      'GET /auth/options': PENDING_OPTIONS,
      'POST /auth/magic-link/confirm': { status: 403, body: { error: 'wrong_browser' } },
    });
    await finish();
    await screen.findByRole('heading', {
      name: 'Open the link in the browser where you asked for it',
    });
    await userEvent.click(screen.getByRole('button', { name: 'Email me a link here' }));
    expect(location.navigations).toEqual([{ kind: 'assign', url: STEP_UP_PATH }]);
  });

  it('still confirms the link on the button', async () => {
    const { location } = setup('#token=wpm_example', {
      'GET /auth/options': PENDING_OPTIONS,
      'POST /auth/magic-link/confirm': { data: { redirect: '/welcome' } },
    });
    await finish();
    await waitFor(() => {
      expect(location.navigations).toEqual([{ kind: 'assign', url: '/welcome' }]);
    });
  });

  it('keeps /login?link=1 when the options fail for another reason', async () => {
    const { location } = setup('', { 'GET /auth/options': { status: 500, body: { error: 'x' } } });
    await screen.findByRole('heading', { name: 'This link is incomplete' });
    await userEvent.click(screen.getByRole('button', { name: 'Email me a new link' }));
    expect(location.navigations).toEqual([{ kind: 'assign', url: '/login?link=1' }]);
  });

  it('keeps /login?link=1 on a 403 that is not onboarding_required', async () => {
    const { location } = setup('', {
      'GET /auth/options': { status: 403, body: { code: 'forbidden' } },
    });
    await screen.findByRole('heading', { name: 'This link is incomplete' });
    await userEvent.click(screen.getByRole('button', { name: 'Email me a new link' }));
    expect(location.navigations).toEqual([{ kind: 'assign', url: '/login?link=1' }]);
  });

  it('has no axe violations on the expired page', async () => {
    const view = setup('#token=old', {
      'GET /auth/options': PENDING_OPTIONS,
      'POST /auth/magic-link/confirm': { status: 400, body: { error: 'invalid_or_expired' } },
    });
    await finish();
    await screen.findByRole('heading', { name: 'This link has expired or was already used' });
    expect(await runAxe(view.container)).toEqual([]);
  });
});
