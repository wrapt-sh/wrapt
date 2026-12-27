import { describe, expect, it } from 'vitest';
import { createStubApi } from '@/data/api';
import { ApiError } from '@wrapt/api-client/query';
import {
  AuthError,
  completeReset,
  confirmMagicLink,
  confirmSignup,
  createAdmin,
  createLocalOwner,
  exchangeSetup,
  getOptions,
  getSetupSession,
  invitePassword,
  requestMagicLink,
  requestReset,
  requestSignup,
  signIn,
  signInLocal,
} from './auth-api';
import { baseOptions, fakePublicApi } from './fixtures';

async function failure(promise: Promise<unknown>): Promise<AuthError> {
  try {
    await promise;
  } catch (error) {
    if (error instanceof AuthError) return error;
    throw error;
  }
  throw new Error('expected the call to fail');
}

describe('getOptions', () => {
  it('reads GET /auth/options', async () => {
    const { api, calls } = fakePublicApi({ 'GET /auth/options': { data: baseOptions } });
    expect(await getOptions(api)).toEqual(baseOptions);
    expect(calls).toEqual([{ key: 'GET /auth/options', body: undefined }]);
  });

  it('maps 503 to unavailable', async () => {
    const { api } = fakePublicApi({
      'GET /auth/options': { status: 503, body: { error: 'unavailable' } },
    });
    expect((await failure(getOptions(api))).kind).toBe('unavailable');
  });

  it('maps the onboarding gate (403 code onboarding_required) to onboarding_required', async () => {
    const { api } = fakePublicApi({
      'GET /auth/options': { status: 403, body: { status: 403, code: 'onboarding_required' } },
    });
    expect((await failure(getOptions(api))).kind).toBe('onboarding_required');
  });

  it('maps any other 403 to other', async () => {
    const { api } = fakePublicApi({
      'GET /auth/options': { status: 403, body: { status: 403, code: 'forbidden' } },
    });
    expect((await failure(getOptions(api))).kind).toBe('other');
  });
});

describe('signIn', () => {
  it('posts the credentials and returns the redirect', async () => {
    const { api, calls } = fakePublicApi({
      'POST /auth/password/sign-in': { data: { redirect: '/inbox' } },
    });
    const target = await signIn(api, {
      email: 'nina.fox@wrapt.example',
      password: 'correct horse battery',
      return: '/inbox',
    });
    expect(target).toBe('/inbox');
    expect(calls).toEqual([
      {
        key: 'POST /auth/password/sign-in',
        body: {
          email: 'nina.fox@wrapt.example',
          password: 'correct horse battery',
          return: '/inbox',
        },
      },
    ]);
  });

  it('maps invalid_credentials', async () => {
    const { api } = fakePublicApi({
      'POST /auth/password/sign-in': { status: 401, body: { error: 'invalid_credentials' } },
    });
    const error = await failure(signIn(api, { email: 'a@b.example', password: 'x' }));
    expect(error.kind).toBe('invalid_credentials');
    expect(error.status).toBe(401);
  });

  it('maps try_again_later with Retry-After seconds', async () => {
    const { api } = fakePublicApi({
      'POST /auth/password/sign-in': {
        status: 429,
        body: { error: 'try_again_later' },
        headers: { 'Retry-After': '45' },
      },
    });
    const error = await failure(signIn(api, { email: 'a@b.example', password: 'x' }));
    expect(error.kind).toBe('throttled');
    expect(error.retryAfterSeconds).toBe(45);
  });

  it('waits a minute when a throttled answer names no time', async () => {
    const { api } = fakePublicApi({
      'POST /auth/password/sign-in': { status: 429, body: { error: 'try_again_later' } },
    });
    const error = await failure(signIn(api, { email: 'a@b.example', password: 'x' }));
    expect(error.retryAfterSeconds).toBe(60);
  });

  it('maps a transport failure to network', async () => {
    const api = createStubApi({
      request: () => Promise.reject(new ApiError({ kind: 'network', status: 0 })),
    });
    expect((await failure(signIn(api, { email: 'a@b.example', password: 'x' }))).kind).toBe(
      'network',
    );
  });
});

describe('reset', () => {
  it('requests a link for an email', async () => {
    const { api, calls } = fakePublicApi({
      'POST /auth/password/reset-request': { data: { status: 'accepted' } },
    });
    await requestReset(api, 'maya.lind@wrapt.example');
    expect(calls[0]).toEqual({
      key: 'POST /auth/password/reset-request',
      body: { email: 'maya.lind@wrapt.example' },
    });
  });

  it('sets the password with the token and returns the redirect', async () => {
    const { api, calls } = fakePublicApi({
      'POST /auth/password/reset': { data: { redirect: '/auth/login' } },
    });
    expect(await completeReset(api, { token: 't', password: 'a long enough pass' })).toBe(
      '/auth/login',
    );
    expect(calls[0]?.body).toEqual({ token: 't', password: 'a long enough pass' });
  });

  it('maps invalid_or_expired', async () => {
    const { api } = fakePublicApi({
      'POST /auth/password/reset': { status: 400, body: { error: 'invalid_or_expired' } },
    });
    expect((await failure(completeReset(api, { token: 't', password: 'p' }))).kind).toBe(
      'invalid_or_expired',
    );
  });

  it('maps invalid_password with its policy code', async () => {
    const { api } = fakePublicApi({
      'POST /auth/password/reset': {
        status: 422,
        body: { error: 'invalid_password', code: 'password_too_common' },
      },
    });
    const error = await failure(completeReset(api, { token: 't', password: 'p' }));
    expect(error.kind).toBe('invalid_password');
    expect(error.passwordCode).toBe('password_too_common');
  });

  it('maps 404 (password sign-in is off) to not_found', async () => {
    const { api } = fakePublicApi({ 'POST /auth/password/reset-request': { status: 404 } });
    expect((await failure(requestReset(api, 'a@b.example'))).kind).toBe('not_found');
  });
});

describe('sign-up', () => {
  it('requests a link and maps signup_closed', async () => {
    const ok = fakePublicApi({ 'POST /auth/signup/request': { data: { status: 'accepted' } } });
    await requestSignup(ok.api, 'lena.brandt@wrapt.example');
    expect(ok.calls[0]?.body).toEqual({ email: 'lena.brandt@wrapt.example' });
    const closed = fakePublicApi({
      'POST /auth/signup/request': { status: 403, body: { error: 'signup_closed' } },
    });
    expect((await failure(requestSignup(closed.api, 'a@b.example'))).kind).toBe('signup_closed');
  });

  it('confirms into a session (domain) or into the approval queue', async () => {
    const domain = fakePublicApi({ 'POST /auth/signup/confirm': { data: { redirect: '/' } } });
    expect(
      await confirmSignup(domain.api, { token: 't', password: 'p', display_name: 'Lena' }),
    ).toEqual({
      kind: 'signed_in',
      redirect: '/',
    });
    expect(domain.calls[0]?.body).toEqual({ token: 't', password: 'p', display_name: 'Lena' });
    const approval = fakePublicApi({
      'POST /auth/signup/confirm': { data: { status: 'pending' } },
    });
    expect(await confirmSignup(approval.api, { token: 't' })).toEqual({ kind: 'pending' });
  });

  it('maps a throttled confirmation', async () => {
    const { api } = fakePublicApi({
      'POST /auth/signup/confirm': {
        status: 429,
        body: { error: 'try_again_later' },
        headers: { 'Retry-After': '10' },
      },
    });
    expect((await failure(confirmSignup(api, { token: 't' }))).retryAfterSeconds).toBe(10);
  });
});

describe('setup', () => {
  it('exchanges the token', async () => {
    const { api, calls } = fakePublicApi({ 'POST /auth/setup/exchange': { data: undefined } });
    await exchangeSetup(api, 'wsetup_abc');
    expect(calls[0]).toEqual({ key: 'POST /auth/setup/exchange', body: { token: 'wsetup_abc' } });
  });

  it('maps a bad token to invalid_or_expired', async () => {
    const { api } = fakePublicApi({
      'POST /auth/setup/exchange': { status: 400, body: { error: 'invalid_or_expired' } },
    });
    expect((await failure(exchangeSetup(api, 'x'))).kind).toBe('invalid_or_expired');
  });

  it('reads the setup session: live, not live, finished', async () => {
    const live = fakePublicApi({ 'GET /auth/setup/session': { data: undefined } });
    expect(await getSetupSession(live.api)).toBe(true);
    const none = fakePublicApi({
      'GET /auth/setup/session': { status: 400, body: { error: 'invalid_or_expired' } },
    });
    expect(await getSetupSession(none.api)).toBe(false);
    const done = fakePublicApi({ 'GET /auth/setup/session': { status: 404 } });
    expect(await getSetupSession(done.api)).toBe(false);
  });

  it('creates the admin with a password and returns the redirect', async () => {
    const { api, calls } = fakePublicApi({
      'POST /auth/setup/admin': { data: { redirect: '/' } },
    });
    expect(
      await createAdmin(api, {
        email: 'maya.lind@wrapt.example',
        display_name: 'Maya Lind',
        preset: 'company',
        password: 'a long enough pass',
      }),
    ).toBe('/');
    expect(calls[0]?.body).toEqual({
      email: 'maya.lind@wrapt.example',
      display_name: 'Maya Lind',
      preset: 'company',
      password: 'a long enough pass',
    });
  });

  it('returns the provider start path of the provider choice as it is', async () => {
    const { api } = fakePublicApi({
      'POST /auth/setup/admin': { data: { redirect: '/auth/google?return=%2Fsetup' } },
    });
    expect(
      await createAdmin(api, {
        email: 'maya.lind@wrapt.example',
        display_name: 'Maya Lind',
        preset: 'personal',
        provider: true,
      }),
    ).toBe('/auth/google?return=%2Fsetup');
  });

  it('maps an unusable email and a missing trusted provider', async () => {
    const email = fakePublicApi({
      'POST /auth/setup/admin': { status: 422, body: { error: 'email_unavailable' } },
    });
    expect(
      (
        await failure(
          createAdmin(email.api, {
            email: 'x',
            display_name: '',
            preset: 'personal',
            password: 'p',
          }),
        )
      ).kind,
    ).toBe('invalid_email');
    const idp = fakePublicApi({
      'POST /auth/setup/admin': { status: 422, body: { error: 'no_trusted_provider' } },
    });
    expect(
      (
        await failure(
          createAdmin(idp.api, {
            email: 'x',
            display_name: '',
            preset: 'personal',
            provider: true,
          }),
        )
      ).kind,
    ).toBe('no_trusted_provider');
  });
});

describe('local owner and local sign-in', () => {
  it('createLocalOwner posts an empty JSON body to /auth/setup/owner and returns the redirect', async () => {
    const { api, calls } = fakePublicApi({
      'POST /auth/setup/owner': { data: { redirect: '/setup' } },
    });
    expect(await createLocalOwner(api)).toBe('/setup');
    expect(calls).toEqual([{ key: 'POST /auth/setup/owner', body: {} }]);
  });

  it.each([
    [403, 'not_local'],
    [409, 'admin_exists'],
  ])('createLocalOwner maps %i %s to its own kind', async (status, error) => {
    const { api } = fakePublicApi({ 'POST /auth/setup/owner': { status, body: { error } } });
    const failed = await failure(createLocalOwner(api));
    expect(failed.kind).toBe(error);
    expect(failed.status).toBe(status);
  });

  it('createLocalOwner maps a missing endpoint to not_found', async () => {
    const { api } = fakePublicApi({ 'POST /auth/setup/owner': { status: 404 } });
    expect((await failure(createLocalOwner(api))).kind).toBe('not_found');
  });

  it('signInLocal posts the return path to /auth/local/sign-in and returns the redirect', async () => {
    const { api, calls } = fakePublicApi({
      'POST /auth/local/sign-in': { data: { redirect: '/inbox' } },
    });
    expect(await signInLocal(api, { return: '/inbox' })).toBe('/inbox');
    expect(calls).toEqual([{ key: 'POST /auth/local/sign-in', body: { return: '/inbox' } }]);
  });

  it('signInLocal sends an empty body without a return and falls back to / without a redirect', async () => {
    const { api, calls } = fakePublicApi({ 'POST /auth/local/sign-in': { data: {} } });
    expect(await signInLocal(api, {})).toBe('/');
    expect(calls).toEqual([{ key: 'POST /auth/local/sign-in', body: {} }]);
  });

  it('signInLocal maps the uniform refusal (404) to not_found', async () => {
    const { api } = fakePublicApi({ 'POST /auth/local/sign-in': { status: 404 } });
    expect((await failure(signInLocal(api, {}))).kind).toBe('not_found');
  });
});

describe('invitePassword', () => {
  it('posts the token, name and password', async () => {
    const { api, calls } = fakePublicApi({
      'POST /auth/invite/password': { data: { redirect: '/welcome' } },
    });
    expect(
      await invitePassword(api, { token: 'hrn_inv_x', password: 'p', display_name: 'Lena Brandt' }),
    ).toBe('/welcome');
    expect(calls[0]?.body).toEqual({
      token: 'hrn_inv_x',
      password: 'p',
      display_name: 'Lena Brandt',
    });
  });

  it('maps the invite refusals', async () => {
    const { api } = fakePublicApi({
      'POST /auth/invite/password': { status: 400, body: { error: 'invite_used' } },
    });
    expect((await failure(invitePassword(api, { token: 't', password: 'p' }))).kind).toBe(
      'invite_used',
    );
  });
});

describe('magic link', () => {
  it('requests a link and sends the return path only when there is one', async () => {
    const { api, calls } = fakePublicApi({
      'POST /auth/magic-link/request': { data: { status: 'accepted' } },
    });
    await requestMagicLink(api, { email: 'maya.lind@wrapt.example' });
    await requestMagicLink(api, { email: 'maya.lind@wrapt.example', return: '/inbox' });
    expect(calls).toEqual([
      {
        key: 'POST /auth/magic-link/request',
        body: { email: 'maya.lind@wrapt.example' },
      },
      {
        key: 'POST /auth/magic-link/request',
        body: { email: 'maya.lind@wrapt.example', return: '/inbox' },
      },
    ]);
  });

  it('maps 404 on the request to not_found', async () => {
    const { api } = fakePublicApi({ 'POST /auth/magic-link/request': { status: 404 } });
    expect((await failure(requestMagicLink(api, { email: 'a@b.example' }))).kind).toBe('not_found');
  });

  it('confirms with the token and returns the redirect', async () => {
    const { api, calls } = fakePublicApi({
      'POST /auth/magic-link/confirm': { data: { redirect: '/inbox' } },
    });
    expect(await confirmMagicLink(api, 'wpm_example')).toBe('/inbox');
    expect(calls).toEqual([
      { key: 'POST /auth/magic-link/confirm', body: { token: 'wpm_example' } },
    ]);
  });

  it('maps invalid_or_expired', async () => {
    const { api } = fakePublicApi({
      'POST /auth/magic-link/confirm': { status: 400, body: { error: 'invalid_or_expired' } },
    });
    expect((await failure(confirmMagicLink(api, 't'))).kind).toBe('invalid_or_expired');
  });

  it('maps wrong_browser', async () => {
    const { api } = fakePublicApi({
      'POST /auth/magic-link/confirm': { status: 403, body: { error: 'wrong_browser' } },
    });
    const error = await failure(confirmMagicLink(api, 't'));
    expect(error.kind).toBe('wrong_browser');
    expect(error.status).toBe(403);
  });

  it('maps a throttled confirm with its wait', async () => {
    const { api } = fakePublicApi({
      'POST /auth/magic-link/confirm': {
        status: 429,
        body: { error: 'try_again_later' },
        headers: { 'Retry-After': '30' },
      },
    });
    const error = await failure(confirmMagicLink(api, 't'));
    expect(error.kind).toBe('throttled');
    expect(error.retryAfterSeconds).toBe(30);
  });
});
