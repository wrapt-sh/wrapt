import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { createFakeLocation } from '@/boot/location';
import { runAxe } from '@/test/axe';
import type { AuthOptions } from './auth-api';
import { baseOptions, fakePublicApi, type FakeRoutes } from './fixtures';
import { SignupConfirmPage } from './SignupConfirmPage';

function setup(options: Partial<AuthOptions>, hash = '#token=tok_abc', routes: FakeRoutes = {}) {
  const { api, calls } = fakePublicApi({
    'GET /auth/options': { data: { ...baseOptions, signup_email: true, ...options } },
    ...routes,
  });
  const location = createFakeLocation(`/signup/confirm${hash}`);
  const replaceUrl = vi.fn();
  const view = render(<SignupConfirmPage api={api} location={location} replaceUrl={replaceUrl} />);
  return { calls, location, replaceUrl, ...view };
}

describe('SignupConfirmPage domain mode', () => {
  it('removes the token from the address and asks for a name and a password', async () => {
    const { replaceUrl } = setup({ signup: 'domain' });
    expect(await screen.findByRole('heading', { name: 'Choose a password' })).toBeVisible();
    expect(replaceUrl).toHaveBeenCalledWith('/signup/confirm');
    expect(screen.getByLabelText('Name')).toBeVisible();
    expect(screen.getByLabelText('Password')).toBeVisible();
  });

  it('creates the account and follows the redirect', async () => {
    const { calls, location } = setup({ signup: 'domain' }, '#token=tok_abc', {
      'POST /auth/signup/confirm': { data: { redirect: '/welcome' } },
    });
    await userEvent.type(await screen.findByLabelText('Name'), 'Lena Brandt');
    await userEvent.type(screen.getByLabelText('Password'), 'a long enough pass');
    await userEvent.click(screen.getByRole('button', { name: 'Create the account' }));
    await waitFor(() => {
      expect(location.navigations).toEqual([{ kind: 'assign', url: '/welcome' }]);
    });
    expect(calls.at(-1)).toEqual({
      key: 'POST /auth/signup/confirm',
      body: { token: 'tok_abc', password: 'a long enough pass', display_name: 'Lena Brandt' },
    });
  });

  it('shows the server policy error under the password', async () => {
    setup({ signup: 'domain' }, '#token=tok_abc', {
      'POST /auth/signup/confirm': {
        status: 422,
        body: { error: 'invalid_password', code: 'password_contains_email' },
      },
    });
    await userEvent.type(await screen.findByLabelText('Password'), 'lena.brandt-password');
    await userEvent.click(screen.getByRole('button', { name: 'Create the account' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'That password contains your email name. Choose another.',
    );
  });

  it('shows the expired page for a used or old link', async () => {
    setup({ signup: 'domain' }, '#token=tok_abc', {
      'POST /auth/signup/confirm': { status: 400, body: { error: 'invalid_or_expired' } },
    });
    await userEvent.type(await screen.findByLabelText('Password'), 'a long enough pass');
    await userEvent.click(screen.getByRole('button', { name: 'Create the account' }));
    expect(
      await screen.findByRole('heading', { name: 'This link has expired or was already used' }),
    ).toBeVisible();
  });
});

describe('SignupConfirmPage approval mode', () => {
  it('confirms, then shows the pending card', async () => {
    const { calls } = setup({ signup: 'approval' }, '#token=tok_abc', {
      'POST /auth/signup/confirm': { data: { status: 'pending' } },
    });
    expect(await screen.findByRole('heading', { name: 'Confirm your address' })).toBeVisible();
    expect(screen.queryByLabelText('Password')).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Confirm' }));
    expect(await screen.findByRole('heading', { name: 'Your request was sent' })).toBeVisible();
    expect(screen.getByText('Waiting for approval.')).toBeVisible();
    expect(calls.at(-1)).toEqual({ key: 'POST /auth/signup/confirm', body: { token: 'tok_abc' } });
  });
});

describe('SignupConfirmPage other states', () => {
  it('asks for the emailed link when the address carries no token', async () => {
    const { calls } = setup({ signup: 'domain' }, '');
    expect(
      await screen.findByRole('heading', { name: 'Open the link from your email' }),
    ).toBeVisible();
    expect(calls.some((c) => c.key === 'POST /auth/signup/confirm')).toBe(false);
  });

  it('shows the refusal in a mode that takes no sign-ups', async () => {
    setup({ signup: 'closed' });
    expect(await screen.findByRole('heading', { name: 'Sign-up is closed' })).toBeVisible();
  });

  it('shows the refusal when the server answers signup_closed', async () => {
    setup({ signup: 'domain' }, '#token=tok_abc', {
      'POST /auth/signup/confirm': { status: 403, body: { error: 'signup_closed' } },
    });
    await userEvent.type(await screen.findByLabelText('Password'), 'a long enough pass');
    await userEvent.click(screen.getByRole('button', { name: 'Create the account' }));
    expect(await screen.findByRole('heading', { name: 'Sign-up is closed' })).toBeVisible();
  });

  it('has no axe violations on the domain form', async () => {
    const { container } = setup({ signup: 'domain' });
    await screen.findByLabelText('Password');
    expect(await runAxe(container)).toEqual([]);
  });
});
