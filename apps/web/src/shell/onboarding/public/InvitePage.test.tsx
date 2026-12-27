import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { createFakeLocation } from '@/boot/location';
import { runAxe } from '@/test/axe';
import { fakePublicApi, guestPreview, memberPreview, type FakeRoutes } from './fixtures';
import { InvitePage, tokenFromHash } from './InvitePage';

function setup(routes: FakeRoutes, hash = '#hrn_inv_mock_member') {
  const { api, calls } = fakePublicApi(routes);
  const location = createFakeLocation(`/invite${hash}`);
  const replaceUrl = vi.fn();
  const view = render(<InvitePage api={api} location={location} replaceUrl={replaceUrl} />);
  return { calls, location, replaceUrl, ...view };
}

describe('tokenFromHash', () => {
  it('reads an invite token from the fragment and nothing else', () => {
    expect(tokenFromHash('#hrn_inv_abc')).toBe('hrn_inv_abc');
    expect(tokenFromHash('#other')).toBe('');
    expect(tokenFromHash('')).toBe('');
  });
});

describe('InvitePage', () => {
  it('reads the token from the fragment, removes it from the URL and previews it', async () => {
    const { calls, replaceUrl } = setup({
      'POST /auth/invite/preview': { data: memberPreview },
    });
    expect(
      await screen.findByRole('heading', { name: 'Maya Ortiz invited you to join Wrapt' }),
    ).toBeVisible();
    expect(replaceUrl).toHaveBeenCalledOnce();
    expect(replaceUrl).toHaveBeenCalledWith('/invite');
    expect(calls).toEqual([
      { key: 'POST /auth/invite/preview', body: { token: 'hrn_inv_mock_member' } },
    ]);
  });

  it('shows the member variant: email, role and what comes next', async () => {
    setup({ 'POST /auth/invite/preview': { data: memberPreview } });
    await screen.findByRole('heading', { level: 1 });
    expect(screen.getByText('lena.brandt@wrapt.example')).toBeVisible();
    expect(screen.getByText('Member')).toBeVisible();
    expect(
      screen.getByText('Next, you will be asked to finish a short setup checklist.'),
    ).toBeVisible();
    expect(screen.getByRole('button', { name: /Continue with Google/ })).toBeEnabled();
  });

  it('shows the guest variant and its fine print', async () => {
    setup({ 'POST /auth/invite/preview': { data: guestPreview } }, '#hrn_inv_mock_guest');
    await screen.findByRole('heading', { level: 1 });
    expect(screen.getByText('ines.duarte@partner.example')).toBeVisible();
    expect(screen.getByText('Guest')).toBeVisible();
    expect(
      screen.getByText('That is all: guests are not asked to connect anything.'),
    ).toBeVisible();
  });

  it('shows the expired page when the preview answers 404', async () => {
    setup({ 'POST /auth/invite/preview': { status: 404, code: 'not_found' } }, '#hrn_inv_nope');
    expect(
      await screen.findByRole('heading', { name: 'This invite link has expired' }),
    ).toBeVisible();
    expect(screen.getByText('Invite links work for 24 hours.')).toBeVisible();
    expect(screen.getByText('Ask an admin for a new one.')).toBeVisible();
  });

  it('shows the expired page, without a request, when there is no token', async () => {
    const { calls } = setup({}, '');
    expect(
      await screen.findByRole('heading', { name: 'This invite link has expired' }),
    ).toBeVisible();
    expect(calls).toEqual([]);
  });

  it.each([
    ['revoked', 'This invite was replaced or revoked'],
    ['expired', 'This invite link has expired'],
  ] as const)('shows the %s page for a closed invite', async (state, title) => {
    setup({ 'POST /auth/invite/preview': { data: { ...memberPreview, state } } });
    expect(await screen.findByRole('heading', { name: title })).toBeVisible();
  });

  it('shows the used page with Sign in when nobody is signed in', async () => {
    setup({ 'POST /auth/invite/preview': { data: { ...memberPreview, state: 'redeemed' } } });
    expect(
      await screen.findByRole('heading', { name: 'This invite link was already used' }),
    ).toBeVisible();
    expect(
      screen.getByText('Sign in with the Google account you were invited with.'),
    ).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Open Wrapt' })).toBeNull();
  });

  it('offers Open Wrapt when the signed-in email is the invite email', async () => {
    const { location } = setup({
      'POST /auth/invite/preview': { data: { ...memberPreview, state: 'redeemed' } },
      'GET /api/v1/me': { data: { user: { email: 'Lena.Brandt@wrapt.example' } } },
    });
    expect(
      await screen.findByText(
        'You are signed in as lena.brandt@wrapt.example. Your account is ready.',
      ),
    ).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Open Wrapt' }));
    expect(location.navigations).toEqual([{ kind: 'assign', url: '/' }]);
  });

  it('offers Sign in when somebody else is signed in, and Sign in goes to the login page', async () => {
    const { location } = setup({
      'POST /auth/invite/preview': { data: { ...memberPreview, state: 'redeemed' } },
      'GET /api/v1/me': { data: { user: { email: 'maya@wrapt.example' } } },
    });
    await userEvent.click(await screen.findByRole('button', { name: /Sign in/ }));
    expect(location.navigations).toEqual([{ kind: 'assign', url: '/auth/login' }]);
  });

  it('Continue with Google posts the token to start and goes to the authorization URL', async () => {
    const { calls, location } = setup({
      'POST /auth/invite/preview': { data: memberPreview },
      'POST /auth/invite/start': { data: { authorization_url: '/auth/login?return=%2Fwelcome' } },
    });
    await userEvent.click(await screen.findByRole('button', { name: /Continue with Google/ }));
    await waitFor(() => {
      expect(location.navigations).toEqual([
        { kind: 'assign', url: '/auth/login?return=%2Fwelcome' },
      ]);
    });
    expect(calls.at(-1)).toEqual({
      key: 'POST /auth/invite/start',
      body: { token: 'hrn_inv_mock_member' },
    });
  });

  it('shows the matching refusal when start answers 409 with a closed state', async () => {
    setup({
      'POST /auth/invite/preview': { data: memberPreview },
      'POST /auth/invite/start': {
        status: 409,
        code: 'conflict',
        extension: { state: 'revoked' },
      },
    });
    await userEvent.click(await screen.findByRole('button', { name: /Continue with Google/ }));
    expect(
      await screen.findByRole('heading', { name: 'This invite was replaced or revoked' }),
    ).toBeVisible();
  });

  it('says so, and keeps the button, when start fails', async () => {
    const { location } = setup({
      'POST /auth/invite/preview': { data: memberPreview },
      'POST /auth/invite/start': { status: 500, code: 'internal' },
    });
    await userEvent.click(await screen.findByRole('button', { name: /Continue with Google/ }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not start the sign-in');
    expect(screen.getByRole('button', { name: /Continue with Google/ })).toBeEnabled();
    expect(location.navigations).toEqual([]);
  });

  it('offers a retry when the preview fails with a server error', async () => {
    const answers = [{ status: 503, code: 'unavailable' }, { data: memberPreview }];
    setup({ 'POST /auth/invite/preview': () => answers.shift() ?? { data: memberPreview } });
    await userEvent.click(await screen.findByRole('button', { name: 'Try again' }));
    expect(
      await screen.findByRole('heading', { name: 'Maya Ortiz invited you to join Wrapt' }),
    ).toBeVisible();
  });

  it('has no axe violations on the invite and on a refusal', async () => {
    const first = setup({ 'POST /auth/invite/preview': { data: memberPreview } });
    await screen.findByRole('heading', { level: 1 });
    expect(await runAxe(first.container)).toEqual([]);
    first.unmount();
    const second = setup({ 'POST /auth/invite/preview': { status: 404 } }, '#hrn_inv_nope');
    await screen.findByRole('heading', { level: 1 });
    expect(await runAxe(second.container)).toEqual([]);
  });
});

describe('InvitePage methods', () => {
  const password = { kind: 'password', slug: 'password', display_name: 'Password' } as const;
  const google = { kind: 'oidc', slug: 'google', display_name: 'Google' } as const;
  const sso = { kind: 'oidc', slug: 'acme-sso', display_name: 'Acme SSO' } as const;
  const withMethods = (methods: readonly (typeof password | typeof google | typeof sso)[]) => ({
    'POST /auth/invite/preview': { data: { ...memberPreview, methods } },
  });

  it('shows the password form, a divider and the provider buttons together', async () => {
    setup(withMethods([password, google, sso]));
    expect(await screen.findByText('Choose how you join.')).toBeVisible();
    expect(screen.getByLabelText('Display name')).toBeVisible();
    expect(screen.getByLabelText('Password')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Join with a password' })).toBeDisabled();
    expect(screen.getByText('or')).toBeVisible();
    expect(screen.getByRole('button', { name: /Continue with Google/ })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Continue with Acme SSO' })).toBeEnabled();
  });

  it('shows only the password form when the password is the only method', async () => {
    setup(withMethods([password]));
    expect(await screen.findByText('Choose a password to join.')).toBeVisible();
    expect(screen.queryByRole('button', { name: /Continue with/ })).toBeNull();
    expect(screen.queryByText('or')).toBeNull();
  });

  it('shows only provider buttons, and starts the chosen provider with its slug', async () => {
    const { calls, location } = setup({
      ...withMethods([google, sso]),
      'POST /auth/invite/start': { data: { authorization_url: '/auth/oidc/acme-sso?x=1' } },
    });
    expect(
      await screen.findByText('Continue with the account you were invited with.'),
    ).toBeVisible();
    expect(screen.queryByLabelText('Password')).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Continue with Acme SSO' }));
    await waitFor(() => {
      expect(location.navigations).toEqual([{ kind: 'assign', url: '/auth/oidc/acme-sso?x=1' }]);
    });
    expect(calls.at(-1)).toEqual({
      key: 'POST /auth/invite/start',
      body: { token: 'hrn_inv_mock_member', provider: 'acme-sso' },
    });
  });

  it('joins with a password and follows the redirect', async () => {
    const { calls, location } = setup({
      ...withMethods([password, google]),
      'POST /auth/invite/password': { data: { redirect: '/welcome' } },
    });
    await userEvent.type(await screen.findByLabelText('Display name'), 'Lena Brandt');
    await userEvent.type(screen.getByLabelText('Password'), 'a long enough pass');
    await userEvent.click(screen.getByRole('button', { name: 'Join with a password' }));
    await waitFor(() => {
      expect(location.navigations).toEqual([{ kind: 'assign', url: '/welcome' }]);
    });
    expect(calls.at(-1)).toEqual({
      key: 'POST /auth/invite/password',
      body: {
        token: 'hrn_inv_mock_member',
        password: 'a long enough pass',
        display_name: 'Lena Brandt',
      },
    });
  });

  it('leaves the name out when it is empty', async () => {
    const { calls } = setup({
      ...withMethods([password]),
      'POST /auth/invite/password': { data: { redirect: '/welcome' } },
    });
    await userEvent.type(await screen.findByLabelText('Password'), 'a long enough pass');
    await userEvent.click(screen.getByRole('button', { name: 'Join with a password' }));
    await waitFor(() => {
      expect(calls.some((c) => c.key === 'POST /auth/invite/password')).toBe(true);
    });
    expect(calls.at(-1)?.body).toEqual({
      token: 'hrn_inv_mock_member',
      password: 'a long enough pass',
    });
  });

  it('shows the server policy error under the password', async () => {
    setup({
      ...withMethods([password]),
      'POST /auth/invite/password': {
        status: 422,
        body: { error: 'invalid_password', code: 'password_too_common' },
      },
    });
    await userEvent.type(await screen.findByLabelText('Password'), 'password1234');
    await userEvent.click(screen.getByRole('button', { name: 'Join with a password' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'That password is too common. Choose another.',
    );
  });

  it('shows the matching refusal when the invite was used meanwhile', async () => {
    setup({
      ...withMethods([password]),
      'POST /auth/invite/password': { status: 400, body: { error: 'invite_used' } },
    });
    await userEvent.type(await screen.findByLabelText('Password'), 'a long enough pass');
    await userEvent.click(screen.getByRole('button', { name: 'Join with a password' }));
    expect(
      await screen.findByRole('heading', { name: 'This invite link was already used' }),
    ).toBeVisible();
  });

  it('says so when the server lists no method at all', async () => {
    setup(withMethods([]));
    expect(await screen.findByRole('alert')).toHaveTextContent('no sign-in method turned on');
  });

  it('has no axe violations with the password form and the providers', async () => {
    const { container } = setup(withMethods([password, google]));
    await screen.findByLabelText('Password');
    expect(await runAxe(container)).toEqual([]);
  });
});
