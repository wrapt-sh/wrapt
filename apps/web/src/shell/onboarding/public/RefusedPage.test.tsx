import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { createFakeLocation } from '@/boot/location';
import { runAxe } from '@/test/axe';
import { fakePublicApi, memberRetry, type FakeRoutes } from './fixtures';
import { refusalFromSearch, RefusedPage } from './RefusedPage';

function setup(search: string, routes: FakeRoutes = {}) {
  const { api, calls } = fakePublicApi(routes);
  const location = createFakeLocation(`/login/refused${search}`);
  const view = render(<RefusedPage api={api} location={location} />);
  return { calls, location, ...view };
}

describe('refusalFromSearch', () => {
  it('maps each reason and falls back to not invited', () => {
    expect(refusalFromSearch('?reason=invite_invalid').kind).toBe('expired');
    expect(refusalFromSearch('?reason=invite_expired').kind).toBe('expired');
    expect(refusalFromSearch('?reason=invite_used').kind).toBe('used');
    expect(refusalFromSearch('?reason=invite_revoked').kind).toBe('revoked');
    expect(refusalFromSearch('?reason=wrong_account').kind).toBe('wrong_account');
    expect(refusalFromSearch('?reason=not_invited')).toEqual({
      kind: 'not_invited',
      pendingHint: false,
    });
    expect(refusalFromSearch('?reason=whatever').kind).toBe('not_invited');
    expect(refusalFromSearch('').kind).toBe('not_invited');
    expect(refusalFromSearch('?reason=not_invited&pending_invite=1').pendingHint).toBe(true);
    // The old, never-sent `hint=pending` does nothing.
    expect(refusalFromSearch('?reason=not_invited&hint=pending').pendingHint).toBe(false);
  });
});

const tryAnother = () => screen.findByRole('button', { name: 'Try another Google account' });

describe('RefusedPage', () => {
  it('not_invited: the plain page and the pending-invite variant', async () => {
    const plain = setup('?reason=not_invited');
    expect(
      await screen.findByRole('heading', { name: 'You have not been invited yet' }),
    ).toBeVisible();
    expect(
      screen.getByText('Wrapt is invite-only. Your Google account is not on the list.'),
    ).toBeVisible();
    expect(screen.getByText('Ask an admin for an invite.')).toBeVisible();
    expect(plain.calls).toEqual([]);
    plain.unmount();
    setup('?reason=not_invited&pending_invite=1');
    expect(
      await screen.findByText(
        'You may have an invite waiting: open the link you were sent, or ask for a new one.',
      ),
    ).toBeVisible();
  });

  it.each([
    ['invite_invalid', 'This invite link has expired', 'Invite links work for 24 hours.'],
    ['invite_expired', 'This invite link has expired', 'Invite links work for 24 hours.'],
    [
      'invite_revoked',
      'This invite was replaced or revoked',
      'An admin sent you a newer link, or withdrew this one.',
    ],
  ])('%s: title, text and who to ask', async (reason, title, text) => {
    const { calls } = setup(`?reason=${reason}`);
    expect(await screen.findByRole('heading', { name: title })).toBeVisible();
    expect(screen.getByText(text)).toBeVisible();
    expect(screen.getByText(/^Ask an admin for a new/)).toBeVisible();
    expect(calls).toEqual([]);
  });

  it('wrong_account: names the invited email and the Workspace domain for a member', async () => {
    setup('?reason=wrong_account', { 'GET /auth/invite/retry': { data: memberRetry } });
    expect(
      await screen.findByRole('heading', { name: 'That Google account is not the one invited' }),
    ).toBeVisible();
    const text = screen.getByText(/and you signed in with another account/);
    expect(text).toHaveTextContent('This invite is for lena.brandt@wrapt.example, and you');
    expect(text).toHaveTextContent('Member invites need a Workspace account (wrapt.example).');
    expect(
      screen.getByText('The link still works for the right account. Nothing was changed.'),
    ).toBeVisible();
  });

  it('wrong_account: a guest invite has no Workspace sentence', async () => {
    setup('?reason=wrong_account', {
      'GET /auth/invite/retry': {
        data: { ...memberRetry, email: 'ines.duarte@partner.example', role: 'guest' },
      },
    });
    const text = await screen.findByText(/and you signed in with another account/);
    expect(text).toHaveTextContent('This invite is for ines.duarte@partner.example');
    expect(text).not.toHaveTextContent('Workspace');
  });

  it('wrong_account: Try another Google account posts start with an empty body and navigates', async () => {
    const { calls, location } = setup('?reason=wrong_account', {
      'GET /auth/invite/retry': { data: memberRetry },
      'POST /auth/invite/start': {
        data: { authorization_url: '/auth/login?prompt=select_account' },
      },
    });
    await userEvent.click(await tryAnother());
    await waitFor(() => {
      expect(location.navigations).toEqual([
        { kind: 'assign', url: '/auth/login?prompt=select_account' },
      ]);
    });
    expect(calls.at(-1)).toEqual({ key: 'POST /auth/invite/start', body: {} });
  });

  it('wrong_account: no retry cookie says to open the invite link again', async () => {
    setup('?reason=wrong_account');
    expect(await screen.findByText(/Open your invite link again/)).toBeVisible();
    expect(screen.queryByRole('button')).toBeNull();
  });

  it('wrong_account: the cookie gone at click time falls back to the same text', async () => {
    setup('?reason=wrong_account', { 'GET /auth/invite/retry': { data: memberRetry } });
    await userEvent.click(await tryAnother());
    expect(await screen.findByText(/Open your invite link again/)).toBeVisible();
  });

  it('wrong_account: a closed invite at click time shows its refusal', async () => {
    setup('?reason=wrong_account', {
      'GET /auth/invite/retry': { data: memberRetry },
      'POST /auth/invite/start': { status: 409, code: 'conflict', extension: { state: 'expired' } },
    });
    await userEvent.click(await tryAnother());
    expect(
      await screen.findByRole('heading', { name: 'This invite link has expired' }),
    ).toBeVisible();
  });

  it('invite_used: Sign in when nobody is signed in, going to the login page', async () => {
    const { location } = setup('?reason=invite_used', {
      'GET /auth/invite/retry': { data: { ...memberRetry, state: 'redeemed' } },
    });
    expect(
      await screen.findByRole('heading', { name: 'This invite link was already used' }),
    ).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Sign in' }));
    expect(location.navigations).toEqual([{ kind: 'assign', url: '/auth/login' }]);
  });

  it('invite_used: Open Wrapt when /me is the invite email', async () => {
    const { location } = setup('?reason=invite_used', {
      'GET /auth/invite/retry': { data: { ...memberRetry, state: 'redeemed' } },
      'GET /api/v1/me': { data: { user: { email: memberRetry.email } } },
    });
    expect(
      await screen.findByText(
        'You are signed in as lena.brandt@wrapt.example. Your account is ready.',
      ),
    ).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Open Wrapt' }));
    expect(location.navigations).toEqual([{ kind: 'assign', url: '/' }]);
  });

  it('invite_used: Sign in without a retry cookie, and /me is not asked', async () => {
    const { calls } = setup('?reason=invite_used');
    expect(await screen.findByRole('button', { name: 'Sign in' })).toBeVisible();
    expect(calls.map((c) => c.key)).toEqual(['GET /auth/invite/retry']);
  });

  it('has no axe violations on the pages with buttons and without', async () => {
    const wrong = setup('?reason=wrong_account', {
      'GET /auth/invite/retry': { data: memberRetry },
    });
    await tryAnother();
    expect(await runAxe(wrong.container)).toEqual([]);
    wrong.unmount();
    const plain = setup('?reason=not_invited');
    await screen.findByRole('heading', { level: 1 });
    expect(await runAxe(plain.container)).toEqual([]);
  });
});
