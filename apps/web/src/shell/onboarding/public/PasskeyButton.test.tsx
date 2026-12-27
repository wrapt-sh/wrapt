import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createFakeLocation } from '@/boot/location';
import { runAxe } from '@/test/axe';
import { fakeAssertion, installWebAuthn, notAllowed } from '@/shell/account/passkeys/fake-webauthn';
import type { AuthOptions } from './auth-api';
import { baseOptions, fakePublicApi, googleProvider, type FakeRoutes } from './fixtures';
import { LoginPage } from './LoginPage';

const START = 'POST /auth/passkey/authenticate/start';
const FINISH = 'POST /auth/passkey/authenticate/finish';
const started = { data: { challenge_id: 'c-1', options: { publicKey: { challenge: 'BAUG' } } } };

const get = vi.fn<() => Promise<Credential | null>>();
let undo: () => void = () => undefined;
afterEach(() => {
  undo();
  undo = () => undefined;
  get.mockReset();
});

function setup(
  options: Partial<AuthOptions>,
  routes: FakeRoutes = {},
  search = '',
  flags: { secure?: boolean; api?: boolean } = {},
) {
  undo = installWebAuthn({ create: vi.fn(), get }, flags);
  get.mockResolvedValue(fakeAssertion());
  const { api, calls } = fakePublicApi({
    'GET /auth/options': { data: { ...baseOptions, passkey: true, ...options } },
    ...routes,
  });
  const location = createFakeLocation(`/login${search}`);
  const view = render(<LoginPage api={api} location={location} />);
  return { calls, location, ...view };
}

describe('Sign in with a passkey (OS6h, plan P3)', () => {
  it('shows the button above the divider, beside the providers, with no extra request', async () => {
    const { calls } = setup({ providers: [googleProvider] });
    const button = await screen.findByRole('button', { name: 'Sign in with a passkey' });
    expect(button).toBeEnabled();
    expect(
      screen.getByText('or').compareDocumentPosition(button) & Node.DOCUMENT_POSITION_PRECEDING,
    ).toBeTruthy();
    expect(screen.getByRole('button', { name: /Sign in with Google/ })).toBeVisible();
    expect(calls.map((c) => c.key)).toEqual(['GET /auth/options']);
  });

  it('puts the button above the divider of a password-only card', async () => {
    setup({ providers: [] });
    expect(await screen.findByRole('button', { name: 'Sign in with a passkey' })).toBeVisible();
    expect(screen.getByText('or')).toBeVisible();
    expect(screen.getByText('Use the email address and password of your account.')).toBeVisible();
  });

  it.each([
    ['the option is off', { passkey: false }, {}],
    ['the option is missing', { passkey: undefined }, {}],
    ['the page is not a secure context', {}, { secure: false }],
    ['the browser has no PublicKeyCredential', {}, { api: false }],
  ])('shows no passkey button when %s', async (_name, options, flags) => {
    setup(options as Partial<AuthOptions>, {}, '', flags);
    await screen.findAllByLabelText('Password');
    expect(screen.queryByRole('button', { name: 'Sign in with a passkey' })).toBeNull();
  });

  it('runs start, get and finish, then follows the redirect with the return kept', async () => {
    const { calls, location } = setup(
      { providers: [] },
      { [START]: started, [FINISH]: { data: { redirect: '/boards/b-1' } } },
      '?return=%2Fboards%2Fb-1',
    );
    await userEvent.click(await screen.findByRole('button', { name: 'Sign in with a passkey' }));
    await waitFor(() => {
      expect(location.navigations).toEqual([{ kind: 'assign', url: '/boards/b-1' }]);
    });
    expect(get).toHaveBeenCalledTimes(1);
    const call = get.mock.calls[0] as unknown as [CredentialRequestOptions];
    expect(call[0]).not.toHaveProperty('mediation');
    expect(calls.map((c) => c.key)).toEqual(['GET /auth/options', START, FINISH]);
    expect(calls[2]?.body).toMatchObject({
      challenge_id: 'c-1',
      return: '/boards/b-1',
      credential: { rawId: 'BAUG', response: { signature: 'MjM0' } },
    });
  });

  it('does not continue by itself to a lone provider when the passkey is on', async () => {
    const { location } = setup({ password: false, providers: [googleProvider] });
    expect(await screen.findByRole('button', { name: 'Sign in with a passkey' })).toBeVisible();
    expect(screen.getByRole('button', { name: /Sign in with Google/ })).toBeVisible();
    expect(location.navigations).toEqual([]);
  });

  it('is a sign-in method of its own when it is the only one', async () => {
    setup({ password: false, providers: [] });
    expect(await screen.findByRole('heading', { name: 'Sign in to Acme' })).toBeVisible();
    expect(screen.getByRole('button', { name: 'Sign in with a passkey' })).toBeVisible();
    expect(screen.queryByText('Sign-in is not configured')).toBeNull();
  });

  it('shows the failure note and keeps the button when the server refuses the passkey', async () => {
    const { location } = setup(
      { providers: [] },
      { [START]: started, [FINISH]: { status: 400, body: { error: 'passkey_failed' } } },
    );
    await userEvent.click(await screen.findByRole('button', { name: 'Sign in with a passkey' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'That passkey did not work. Try again or use another way.',
    );
    expect(screen.getByRole('button', { name: 'Sign in with a passkey' })).toBeEnabled();
    expect(location.navigations).toEqual([]);
  });

  it('shows the same note when the person dismisses the browser prompt', async () => {
    setup({ providers: [] }, { [START]: started });
    get.mockRejectedValue(notAllowed());
    await userEvent.click(await screen.findByRole('button', { name: 'Sign in with a passkey' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('That passkey did not work.');
  });

  it('says how long to wait when throttled', async () => {
    setup(
      { providers: [] },
      {
        [START]: {
          status: 429,
          body: { error: 'try_again_later' },
          headers: { 'Retry-After': '120' },
        },
      },
    );
    await userEvent.click(await screen.findByRole('button', { name: 'Sign in with a passkey' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Too many attempts. Try again in 2 minutes.',
    );
  });

  it('has no axe violations with the passkey button', async () => {
    const { container } = setup({ providers: [googleProvider] });
    await screen.findByRole('button', { name: 'Sign in with a passkey' });
    expect(await runAxe(container)).toEqual([]);
  });
});
