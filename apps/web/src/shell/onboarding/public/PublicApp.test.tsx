import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { createFakeLocation } from '@/boot/location';
import { baseOptions, fakePublicApi, memberPreview, type FakeRoutes } from './fixtures';
import { isPublicPath, PublicApp } from './PublicApp';

describe('isPublicPath', () => {
  it.each([
    '/login',
    '/login/refused',
    '/login/magic',
    '/signup',
    '/signup/confirm',
    '/reset',
    '/invite',
    '/setup',
    '/setup/local',
  ])('serves %s before sign-in', (path) => {
    expect(isPublicPath(path)).toBe(true);
  });

  it.each(['/', '/welcome', '/auth/login', '/login/other', '/setup/extra', '/signup/x', '/inbox'])(
    'does not serve %s before sign-in',
    (path) => {
      expect(isPublicPath(path)).toBe(false);
    },
  );
});

function show(url: string, routes: FakeRoutes) {
  const { api } = fakePublicApi(routes);
  return render(
    <PublicApp api={api} location={createFakeLocation(url)} replaceUrl={() => undefined} />,
  );
}

describe('PublicApp', () => {
  it('renders the sign-in page at /login', async () => {
    show('/login', { 'GET /auth/options': { data: { ...baseOptions, providers: [] } } });
    expect(await screen.findByRole('heading', { name: 'Sign in to Acme' })).toBeVisible();
  });

  it('renders the refusal page at /login/refused', async () => {
    show('/login/refused?reason=not_invited', {});
    expect(
      await screen.findByRole('heading', { name: 'You have not been invited yet' }),
    ).toBeVisible();
  });

  it('renders the sign-up page at /signup', async () => {
    show('/signup', {
      'GET /auth/options': {
        data: { ...baseOptions, signup: 'domain', signup_email: true },
      },
    });
    expect(await screen.findByRole('heading', { name: 'Request access to Acme' })).toBeVisible();
  });

  it('renders the sign-up confirmation at /signup/confirm', async () => {
    show('/signup/confirm#token=abc', {
      'GET /auth/options': { data: { ...baseOptions, signup: 'domain', signup_email: true } },
    });
    expect(await screen.findByRole('heading', { name: 'Choose a password' })).toBeVisible();
  });

  it('renders the email-link confirmation at /login/magic', async () => {
    show('/login/magic#token=wpm_example', { 'GET /auth/options': { data: baseOptions } });
    expect(await screen.findByRole('heading', { name: 'Finish signing in to Acme' })).toBeVisible();
  });

  it('renders the reset page at /reset', async () => {
    show('/reset', { 'GET /auth/options': { data: baseOptions } });
    expect(await screen.findByRole('heading', { name: 'Reset your password' })).toBeVisible();
  });

  it('renders the invite page at /invite', async () => {
    show('/invite#hrn_inv_mock_member', {
      'POST /auth/invite/preview': { data: memberPreview },
    });
    expect(
      await screen.findByRole('heading', { name: 'Maya Ortiz invited you to join Wrapt' }),
    ).toBeVisible();
  });

  it('renders the Start screen at /setup when nobody is signed in', async () => {
    show('/setup', {
      'GET /auth/options': {
        data: { ...baseOptions, setup: 'pending', admin_exists: false },
      },
      'GET /auth/setup/session': { status: 400, body: { error: 'invalid_or_expired' } },
    });
    expect(await screen.findByRole('heading', { name: 'Welcome to Wrapt' })).toBeVisible();
    // A page of its own, not a card in the page of the sign-in screens.
    expect(screen.getAllByRole('main')).toHaveLength(1);
  });
});
