import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { createFakeLocation } from '@/boot/location';
import { runAxe } from '@/test/axe';
import type { AuthOptions } from './auth-api';
import { acmeSso, baseOptions, fakePublicApi, googleProvider, type FakeRoutes } from './fixtures';
import { LoginPage, returnPathFrom, startUrl } from './LoginPage';

function setup(options: Partial<AuthOptions>, search = '', routes: FakeRoutes = {}) {
  const { api, calls } = fakePublicApi({
    'GET /auth/options': { data: { ...baseOptions, ...options } },
    ...routes,
  });
  const location = createFakeLocation(`/login${search}`);
  const view = render(<LoginPage api={api} location={location} />);
  return { calls, location, ...view };
}

const google = googleProvider;

describe('returnPathFrom', () => {
  it.each([
    ['?return=%2Finbox%3Fx%3D1', '/inbox?x=1'],
    ['?return=%2F', '/'],
    ['', undefined],
    ['?return=', undefined],
    ['?return=https%3A%2F%2Fevil.example', undefined],
    ['?return=%2F%2Fevil.example', undefined],
    ['?return=%2F%5Cevil.example', undefined],
    ['?return=inbox', undefined],
  ])('reads %s as %s', (search, expected) => {
    expect(returnPathFrom(search)).toBe(expected);
  });
});

describe('startUrl', () => {
  it('adds the return to a provider start path', () => {
    expect(startUrl(google, '/inbox')).toBe('/auth/google?return=%2Finbox');
    expect(startUrl(google, undefined)).toBe('/auth/google');
    expect(startUrl({ ...google, start_path: '/auth/x?a=1' }, '/b')).toBe(
      '/auth/x?a=1&return=%2Fb',
    );
  });
});

describe('LoginPage methods', () => {
  it('shows the providers, a divider and the password form together', async () => {
    setup({ providers: [google, acmeSso] });
    expect(await screen.findByRole('heading', { name: 'Sign in to Acme' })).toBeVisible();
    expect(screen.getByText('Choose how you sign in.')).toBeVisible();
    expect(screen.getByRole('button', { name: /Sign in with Google/ })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Sign in with Acme SSO' })).toBeEnabled();
    expect(screen.getByText('or')).toBeVisible();
    expect(screen.getByLabelText('Email')).toBeVisible();
    expect(screen.getByLabelText('Password')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Sign in' })).toBeEnabled();
  });

  it('shows only the password form when no provider is enabled', async () => {
    setup({ providers: [] });
    expect(await screen.findByLabelText('Password')).toBeVisible();
    expect(screen.getByText('Use the email address and password of your account.')).toBeVisible();
    expect(screen.queryByText('or')).toBeNull();
    expect(screen.queryByRole('button', { name: /Sign in with/ })).toBeNull();
  });

  it('shows only the provider buttons when password sign-in is off', async () => {
    const { location } = setup({ password: false, providers: [google, acmeSso] });
    await userEvent.click(await screen.findByRole('button', { name: 'Sign in with Acme SSO' }));
    expect(screen.queryByLabelText('Password')).toBeNull();
    expect(screen.queryByText('or')).toBeNull();
    expect(location.navigations).toEqual([{ kind: 'assign', url: '/auth/oidc/acme-sso' }]);
  });

  it('keeps the return path on a provider start', async () => {
    const { location } = setup({ providers: [google, acmeSso] }, '?return=%2Finbox');
    await userEvent.click(await screen.findByRole('button', { name: /Sign in with Google/ }));
    expect(location.navigations).toEqual([{ kind: 'assign', url: '/auth/google?return=%2Finbox' }]);
  });

  it('continues to a lone provider by itself, with a Continue fallback', async () => {
    const { location } = setup({ password: false, providers: [google] }, '?return=%2Fboards');
    expect(await screen.findByRole('heading', { name: 'Taking you to Google…' })).toBeVisible();
    await waitFor(() => {
      expect(location.navigations).toEqual([
        { kind: 'assign', url: '/auth/google?return=%2Fboards' },
      ]);
    });
    await userEvent.click(screen.getByRole('button', { name: 'Continue' }));
    expect(location.navigations).toHaveLength(2);
    expect(screen.queryByLabelText('Password')).toBeNull();
  });

  it('says so when no sign-in method is enabled', async () => {
    setup({ password: false, providers: [] });
    expect(await screen.findByRole('heading', { name: 'Sign-in is not configured' })).toBeVisible();
    expect(screen.queryByRole('button')).toBeNull();
  });

  it('offers a retry when the options cannot be read', async () => {
    const answers = [{ status: 503, body: { error: 'unavailable' } }, { data: baseOptions }];
    setup({}, '', {
      'GET /auth/options': () => answers.shift() ?? { data: baseOptions },
    });
    await userEvent.click(await screen.findByRole('button', { name: 'Try again' }));
    expect(await screen.findByRole('heading', { name: 'Sign in to Acme' })).toBeVisible();
  });
});

describe('LoginPage setup state', () => {
  it('goes to /setup, replacing the page, while setup is pending and nobody is admin', async () => {
    const { location, calls } = setup({ setup: 'pending', admin_exists: false });
    await waitFor(() => {
      expect(location.navigations).toEqual([{ kind: 'replace', url: '/setup' }]);
    });
    expect(calls.map((c) => c.key)).toEqual(['GET /auth/options']);
    expect(screen.queryByLabelText('Password')).toBeNull();
    expect(screen.queryByRole('heading', { name: 'Set up Acme first' })).toBeNull();
    expect(screen.queryByText(/wrapt-server/)).toBeNull();
  });

  it('goes to /setup even when a provider exists: no sign-in beside the setup flow', async () => {
    const { location } = setup(
      { setup: 'pending', admin_exists: false, providers: [google] },
      '?return=%2Fsetup',
    );
    await waitFor(() => {
      expect(location.navigations).toEqual([{ kind: 'replace', url: '/setup' }]);
    });
    expect(screen.queryByRole('button', { name: /Sign in with Google/ })).toBeNull();
  });

  it('keeps the normal form, plus a notice, when setup is pending and an admin exists', async () => {
    setup({ setup: 'pending', admin_exists: true });
    expect(await screen.findByLabelText('Password')).toBeVisible();
    expect(
      screen.getByText('Setup is not finished. Sign in as the administrator to continue.'),
    ).toBeVisible();
    expect(screen.queryByRole('heading', { name: 'Set up Acme first' })).toBeNull();
  });
});

describe('LoginPage local sign-in', () => {
  const local: Partial<AuthOptions> = { local: true, local_sign_in: true };

  it('signs in at once from this computer, with no form, and goes to where it was going', async () => {
    const { location, calls } = setup(local, '?return=%2Finbox', {
      'POST /auth/local/sign-in': { data: { redirect: '/inbox' } },
    });
    await waitFor(() => {
      expect(location.navigations).toEqual([{ kind: 'assign', url: '/inbox' }]);
    });
    expect(calls).toEqual([
      { key: 'GET /auth/options', body: undefined },
      { key: 'POST /auth/local/sign-in', body: { return: '/inbox' } },
    ]);
    expect(screen.queryByLabelText('Password')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Sign in' })).toBeNull();
  });

  it('sends no return when the address has none', async () => {
    const { location, calls } = setup(local, '', {
      'POST /auth/local/sign-in': { data: { redirect: '/' } },
    });
    await waitFor(() => {
      expect(location.navigations).toEqual([{ kind: 'assign', url: '/' }]);
    });
    expect(calls.at(-1)).toEqual({ key: 'POST /auth/local/sign-in', body: {} });
  });

  it('shows the normal page when the local sign-in fails', async () => {
    const { location } = setup({ ...local, providers: [] }, '', {
      'POST /auth/local/sign-in': { status: 404 },
    });
    expect(await screen.findByLabelText('Password')).toBeVisible();
    expect(screen.getByRole('heading', { name: 'Sign in to Acme' })).toBeVisible();
    expect(location.navigations).toEqual([]);
  });

  it('posts nothing when the server does not offer it', async () => {
    const { calls } = setup({ local: true, local_sign_in: false, providers: [] });
    expect(await screen.findByLabelText('Password')).toBeVisible();
    expect(calls.map((c) => c.key)).toEqual(['GET /auth/options']);
  });
});

describe('LoginPage footer', () => {
  it('points an invite-only instance at the admins', async () => {
    setup({ signup: 'invite' });
    expect(
      await screen.findByText('Accounts are by invitation. Ask an admin for an invite.'),
    ).toBeVisible();
    expect(screen.queryByRole('link', { name: 'Request access' })).toBeNull();
  });

  it('points a closed instance at the admins too', async () => {
    setup({ signup: 'closed' });
    expect(
      await screen.findByText('Accounts are by invitation. Ask an admin for an invite.'),
    ).toBeVisible();
  });

  it.each(['domain', 'approval'] as const)(
    'offers the emailed request in %s mode when the options say so',
    async (signup) => {
      setup({ signup, signup_email: true });
      expect(await screen.findByRole('link', { name: 'Request access' })).toHaveAttribute(
        'href',
        '/signup',
      );
    },
  );

  it('points at the provider buttons when the emailed path is not available', async () => {
    setup({ signup: 'domain', signup_email: false });
    expect(await screen.findByText('No account? Use a provider above to sign up.')).toBeVisible();
    expect(screen.queryByRole('link', { name: 'Request access' })).toBeNull();
  });
});

describe('LoginPage password sign-in', () => {
  async function fill(email: string, password: string) {
    await userEvent.type(await screen.findByLabelText('Email'), email);
    await userEvent.type(screen.getByLabelText('Password'), password);
    await userEvent.click(screen.getByRole('button', { name: 'Sign in' }));
  }

  it('posts JSON and follows the redirect', async () => {
    const { calls, location } = setup({ providers: [] }, '', {
      'POST /auth/password/sign-in': { data: { redirect: '/inbox' } },
    });
    await fill('nina.fox@wrapt.example', 'correct horse battery');
    await waitFor(() => {
      expect(location.navigations).toEqual([{ kind: 'assign', url: '/inbox' }]);
    });
    expect(calls.at(-1)).toEqual({
      key: 'POST /auth/password/sign-in',
      body: { email: 'nina.fox@wrapt.example', password: 'correct horse battery' },
    });
  });

  it('sends a same-origin return and follows what the server answers', async () => {
    const { calls, location } = setup({ providers: [] }, '?return=%2Fboards%2Fb-1', {
      'POST /auth/password/sign-in': { data: { redirect: '/boards/b-1' } },
    });
    await fill('nina.fox@wrapt.example', 'pw');
    await waitFor(() => {
      expect(location.navigations).toEqual([{ kind: 'assign', url: '/boards/b-1' }]);
    });
    expect(calls.at(-1)?.body).toMatchObject({ return: '/boards/b-1' });
  });

  it('never sends a return that is another host', async () => {
    const { calls } = setup({ providers: [] }, '?return=%2F%2Fevil.example', {
      'POST /auth/password/sign-in': { data: { redirect: '/' } },
    });
    await fill('nina.fox@wrapt.example', 'pw');
    await waitFor(() => {
      expect(calls.some((c) => c.key === 'POST /auth/password/sign-in')).toBe(true);
    });
    expect(calls.at(-1)?.body).not.toHaveProperty('return');
  });

  it('shows the wrong-credentials message and marks the password invalid', async () => {
    const { location } = setup({ providers: [] }, '', {
      'POST /auth/password/sign-in': { status: 401, body: { error: 'invalid_credentials' } },
    });
    await fill('nina.fox@wrapt.example', 'nope');
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'The email address or password is not right.',
    );
    expect(screen.getByLabelText('Password')).toHaveAttribute('aria-invalid', 'true');
    expect(screen.getByRole('button', { name: 'Sign in' })).toBeEnabled();
    expect(location.navigations).toEqual([]);
  });

  it('shows the throttled message and keeps the button off until the wait is over', async () => {
    setup({ providers: [] }, '', {
      'POST /auth/password/sign-in': {
        status: 429,
        body: { error: 'try_again_later' },
        headers: { 'Retry-After': '1' },
      },
    });
    await fill('nina.fox@wrapt.example', 'pw');
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Too many attempts. Try again in a minute.',
    );
    expect(screen.getByRole('button', { name: 'Sign in' })).toBeDisabled();
    await waitFor(
      () => {
        expect(screen.getByRole('button', { name: 'Sign in' })).toBeEnabled();
      },
      { timeout: 3000 },
    );
  });

  it('says something went wrong on any other failure', async () => {
    setup({ providers: [] }, '', {
      'POST /auth/password/sign-in': { status: 500, body: { error: 'internal' } },
    });
    await fill('nina.fox@wrapt.example', 'pw');
    expect(await screen.findByRole('alert')).toHaveTextContent('Something went wrong. Try again.');
  });

  it('shows Forgot password only when the instance can send mail', async () => {
    const withMail = setup({ providers: [], mail: true });
    expect(await screen.findByRole('link', { name: 'Forgot password?' })).toHaveAttribute(
      'href',
      '/reset',
    );
    withMail.unmount();
    setup({ providers: [], mail: false });
    expect(await screen.findByText('Ask an admin for a reset link')).toBeVisible();
    expect(screen.queryByRole('link', { name: 'Forgot password?' })).toBeNull();
  });
});

describe('LoginPage email link', () => {
  const accepted: FakeRoutes = {
    'POST /auth/magic-link/request': { data: { status: 'accepted' } },
  };

  it('offers the link below the password form when magic_link is on', async () => {
    setup({ providers: [], magic_link: true });
    expect(await screen.findByLabelText('Password')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Email me a sign-in link' })).toBeVisible();
  });

  it('does not offer the link when magic_link is off', async () => {
    setup({ providers: [google], magic_link: false });
    await screen.findByLabelText('Password');
    expect(screen.queryByRole('button', { name: 'Email me a sign-in link' })).toBeNull();
  });

  it('opens the address form in the card and goes back to the methods', async () => {
    const { calls } = setup(
      { providers: [google], magic_link: true },
      '?return=%2Fboards',
      accepted,
    );
    await userEvent.click(await screen.findByRole('button', { name: 'Email me a sign-in link' }));
    expect(screen.getByRole('heading', { name: 'Email me a sign-in link' })).toBeVisible();
    expect(screen.queryByLabelText('Password')).toBeNull();
    await userEvent.type(screen.getByLabelText('Email'), 'maya.lind@wrapt.example');
    await userEvent.click(screen.getByRole('button', { name: 'Send the link' }));
    expect(await screen.findByRole('heading', { name: 'Check your email' })).toBeVisible();
    expect(calls.at(-1)).toEqual({
      key: 'POST /auth/magic-link/request',
      body: { email: 'maya.lind@wrapt.example', return: '/boards' },
    });
  });

  it('returns to the methods with Back to sign-in', async () => {
    setup({ providers: [google], magic_link: true });
    await userEvent.click(await screen.findByRole('button', { name: 'Email me a sign-in link' }));
    await userEvent.click(screen.getByRole('button', { name: 'Back to sign-in' }));
    expect(await screen.findByLabelText('Password')).toBeVisible();
  });

  it('opens the form at once for ?link=1', async () => {
    setup({ providers: [google], magic_link: true }, '?link=1');
    expect(await screen.findByRole('heading', { name: 'Email me a sign-in link' })).toBeVisible();
  });

  it('shows the form directly when it is the only method, not "not configured"', async () => {
    const { location } = setup({ password: false, providers: [], magic_link: true });
    expect(await screen.findByRole('heading', { name: 'Email me a sign-in link' })).toBeVisible();
    expect(screen.getByLabelText('Email')).toBeVisible();
    expect(screen.queryByRole('heading', { name: 'Sign-in is not configured' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Back to sign-in' })).toBeNull();
    expect(location.navigations).toEqual([]);
  });

  it('shows one provider and the link together without continuing by itself', async () => {
    const { location } = setup({ password: false, providers: [google], magic_link: true });
    expect(await screen.findByRole('heading', { name: 'Sign in to Acme' })).toBeVisible();
    expect(screen.getByRole('button', { name: /Sign in with Google/ })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Email me a sign-in link' })).toBeEnabled();
    expect(screen.queryByRole('heading', { name: 'Taking you to Google…' })).toBeNull();
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(location.navigations).toEqual([]);
  });
});

describe('LoginPage accessibility', () => {
  it('has no axe violations with providers, divider and form', async () => {
    const { container } = setup({ providers: [google, acmeSso] });
    await screen.findByLabelText('Password');
    expect(await runAxe(container)).toEqual([]);
  });
});
