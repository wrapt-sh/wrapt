import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { createFakeLocation } from '@/boot/location';
import { runAxe } from '@/test/axe';
import type { AuthOptions } from './auth-api';
import { baseOptions, fakePublicApi, type FakeRoutes } from './fixtures';
import { ResetPage } from './ResetPage';

function setup(hash = '', routes: FakeRoutes = {}, options: Partial<AuthOptions> = {}) {
  const { api, calls } = fakePublicApi({
    'GET /auth/options': { data: { ...baseOptions, ...options } },
    ...routes,
  });
  const location = createFakeLocation(`/reset${hash}`);
  const replaceUrl = vi.fn();
  const view = render(<ResetPage api={api} location={location} replaceUrl={replaceUrl} />);
  return { calls, location, replaceUrl, ...view };
}

describe('ResetPage request', () => {
  it('asks for an email and shows the same answer whatever the address', async () => {
    const { calls } = setup('', {
      'POST /auth/password/reset-request': { data: { status: 'accepted' } },
    });
    await userEvent.type(await screen.findByLabelText('Email'), 'maya.lind@wrapt.example');
    await userEvent.click(screen.getByRole('button', { name: 'Send the link' }));
    expect(await screen.findByRole('heading', { name: 'Check your email' })).toBeVisible();
    expect(screen.getByText('maya.lind@wrapt.example')).toBeVisible();
    expect(calls.at(-1)).toEqual({
      key: 'POST /auth/password/reset-request',
      body: { email: 'maya.lind@wrapt.example' },
    });
  });

  it('lets the person go back and try another address', async () => {
    setup('', { 'POST /auth/password/reset-request': { data: { status: 'accepted' } } });
    await userEvent.type(await screen.findByLabelText('Email'), 'wrong@wrapt.example');
    await userEvent.click(screen.getByRole('button', { name: 'Send the link' }));
    await userEvent.click(await screen.findByRole('button', { name: 'Try again' }));
    expect(await screen.findByLabelText('Email')).toBeVisible();
  });

  it('says the instance cannot send mail when mail is off', async () => {
    setup(
      '',
      { 'POST /auth/password/reset-request': { data: { status: 'accepted' } } },
      { mail: false },
    );
    await userEvent.type(await screen.findByLabelText('Email'), 'maya.lind@wrapt.example');
    await userEvent.click(screen.getByRole('button', { name: 'Send the link' }));
    expect(
      await screen.findByRole('heading', { name: 'No email from this instance' }),
    ).toBeVisible();
  });

  it('shows a failure and stays on the form', async () => {
    setup('', {
      'POST /auth/password/reset-request': { status: 503, body: { error: 'unavailable' } },
    });
    await userEvent.type(await screen.findByLabelText('Email'), 'maya.lind@wrapt.example');
    await userEvent.click(screen.getByRole('button', { name: 'Send the link' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Something went wrong. Try again.');
  });
});

describe('ResetPage new password', () => {
  it('reads the fragment token, removes it from the address and shows the new-password form', async () => {
    const { replaceUrl } = setup('#token=tok_123');
    expect(await screen.findByRole('heading', { name: 'Choose a new password' })).toBeVisible();
    expect(replaceUrl).toHaveBeenCalledWith('/reset');
    expect(screen.getByLabelText('New password')).toHaveAttribute('type', 'password');
    expect(screen.getByText('At least 12 characters')).toBeVisible();
  });

  it('sets the password with the token and then offers sign in', async () => {
    const { calls, location } = setup('#token=tok_123', {
      'POST /auth/password/reset': { data: { redirect: '/auth/login' } },
    });
    await userEvent.type(await screen.findByLabelText('New password'), 'a long enough pass');
    await userEvent.click(screen.getByRole('button', { name: 'Set the password' }));
    expect(await screen.findByRole('heading', { name: 'Password set' })).toBeVisible();
    expect(calls.at(-1)).toEqual({
      key: 'POST /auth/password/reset',
      body: { token: 'tok_123', password: 'a long enough pass' },
    });
    await userEvent.click(screen.getByRole('button', { name: 'Sign in' }));
    expect(location.navigations).toEqual([{ kind: 'assign', url: '/login' }]);
  });

  it('shows the server policy error under the field, and keeps the form', async () => {
    setup('#token=tok_123', {
      'POST /auth/password/reset': {
        status: 422,
        body: { error: 'invalid_password', code: 'password_too_common' },
      },
    });
    await userEvent.type(await screen.findByLabelText('New password'), 'password1234');
    await userEvent.click(screen.getByRole('button', { name: 'Set the password' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'That password is too common. Choose another.',
    );
    expect(screen.getByLabelText('New password')).toHaveAttribute('aria-invalid', 'true');
  });

  it('shows the expired-link page and a way to request a new link', async () => {
    setup('#token=old', {
      'POST /auth/password/reset': { status: 400, body: { error: 'invalid_or_expired' } },
    });
    await userEvent.type(await screen.findByLabelText('New password'), 'a long enough pass');
    await userEvent.click(screen.getByRole('button', { name: 'Set the password' }));
    expect(
      await screen.findByRole('heading', { name: 'This link has expired or was already used' }),
    ).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Request a new link' }));
    expect(await screen.findByRole('heading', { name: 'Reset your password' })).toBeVisible();
  });

  it('has no axe violations on the request and the new-password forms', async () => {
    const first = setup('');
    await screen.findByLabelText('Email');
    expect(await runAxe(first.container)).toEqual([]);
    first.unmount();
    const second = setup('#token=tok_123');
    await screen.findByLabelText('New password');
    expect(await runAxe(second.container)).toEqual([]);
  });
});
