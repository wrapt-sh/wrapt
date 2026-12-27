import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { createFakeLocation } from '@/boot/location';
import { runAxe } from '@/test/axe';
import type { AuthOptions } from './auth-api';
import { acmeSso, baseOptions, fakePublicApi, googleProvider, type FakeRoutes } from './fixtures';
import { SignupPage } from './SignupPage';

function setup(options: Partial<AuthOptions>, routes: FakeRoutes = {}) {
  const { api, calls } = fakePublicApi({
    'GET /auth/options': { data: { ...baseOptions, ...options } },
    ...routes,
  });
  const location = createFakeLocation('/signup');
  const view = render(<SignupPage api={api} location={location} />);
  return { calls, location, ...view };
}

const emailed = { signup: 'domain', signup_email: true } as const;

describe('SignupPage email request', () => {
  it('asks for an email in domain mode and shows the check-your-email card', async () => {
    const { calls } = setup(emailed, {
      'POST /auth/signup/request': { data: { status: 'accepted' } },
    });
    expect(await screen.findByRole('heading', { name: 'Request access to Acme' })).toBeVisible();
    expect(screen.getByText(/Anyone with an email address in the company domain/)).toBeVisible();
    await userEvent.type(screen.getByLabelText('Email'), 'lena.brandt@wrapt.example');
    await userEvent.click(screen.getByRole('button', { name: 'Send the link' }));
    expect(await screen.findByRole('heading', { name: 'Check your email' })).toBeVisible();
    expect(screen.getByText('lena.brandt@wrapt.example')).toBeVisible();
    expect(calls.at(-1)).toEqual({
      key: 'POST /auth/signup/request',
      body: { email: 'lena.brandt@wrapt.example' },
    });
  });

  it('describes the approval mode and sends the link again on request', async () => {
    const { calls } = setup(
      { signup: 'approval', signup_email: true },
      { 'POST /auth/signup/request': { data: { status: 'accepted' } } },
    );
    expect(await screen.findByText(/An administrator then decides on your request/)).toBeVisible();
    await userEvent.type(screen.getByLabelText('Email'), 'lena.brandt@wrapt.example');
    await userEvent.click(screen.getByRole('button', { name: 'Send the link' }));
    await userEvent.click(await screen.findByRole('button', { name: 'Send it again' }));
    expect(calls.filter((c) => c.key === 'POST /auth/signup/request')).toHaveLength(2);
    await userEvent.click(screen.getByRole('button', { name: 'use another address' }));
    expect(await screen.findByLabelText('Email')).toBeVisible();
  });

  it('shows the refusal when the server says sign-up is closed', async () => {
    setup(emailed, {
      'POST /auth/signup/request': { status: 403, body: { error: 'signup_closed' } },
    });
    await userEvent.type(await screen.findByLabelText('Email'), 'lena.brandt@wrapt.example');
    await userEvent.click(screen.getByRole('button', { name: 'Send the link' }));
    expect(await screen.findByRole('heading', { name: 'Sign-up is closed' })).toBeVisible();
  });

  it('shows a failure and keeps the form', async () => {
    setup(emailed, {
      'POST /auth/signup/request': { status: 429, body: { error: 'try_again_later' } },
    });
    await userEvent.type(await screen.findByLabelText('Email'), 'lena.brandt@wrapt.example');
    await userEvent.click(screen.getByRole('button', { name: 'Send the link' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Too many attempts');
    expect(screen.getByLabelText('Email')).toBeVisible();
  });
});

describe('SignupPage without the emailed path', () => {
  it('shows the provider buttons instead of an email form', async () => {
    const { location } = setup({
      signup: 'domain',
      signup_email: false,
      providers: [googleProvider, acmeSso],
    });
    expect(await screen.findByRole('heading', { name: 'Sign up for Acme' })).toBeVisible();
    expect(screen.queryByLabelText('Email')).toBeNull();
    expect(screen.getByText(/No email is sent/)).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Sign up with Acme SSO' }));
    expect(location.navigations).toEqual([{ kind: 'assign', url: '/auth/oidc/acme-sso' }]);
    expect(screen.getByRole('button', { name: 'Sign up with Google' })).toBeEnabled();
  });

  it('shows the refusal when there is no provider either', async () => {
    setup({ signup: 'approval', signup_email: false, providers: [] });
    expect(await screen.findByRole('heading', { name: 'Sign-up is closed' })).toBeVisible();
  });
});

describe('SignupPage closed', () => {
  it.each(['closed', 'invite'] as const)('shows the refusal in %s mode', async (signup) => {
    setup({ signup });
    expect(await screen.findByRole('heading', { name: 'Sign-up is closed' })).toBeVisible();
    expect(screen.getByText('Ask an admin for an invite.')).toBeVisible();
    expect(screen.queryByLabelText('Email')).toBeNull();
  });

  it('has no axe violations on the form', async () => {
    const { container } = setup(emailed);
    await screen.findByLabelText('Email');
    expect(await runAxe(container)).toEqual([]);
  });
});
