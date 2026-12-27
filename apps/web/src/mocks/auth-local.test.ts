import { afterEach, describe, expect, it } from 'vitest';
import type { AuthOptions } from '@/shell/onboarding/public/auth-api';
import { MOCK_AUTH_KEY } from './auth';
import { currentMockSession, endMockSession, mockState } from './state';
import { BASE, maya, mockServer } from './test-helpers';

mockServer(() => undefined);

const scenario = (name: string) => {
  globalThis.localStorage.setItem(MOCK_AUTH_KEY, name);
};
afterEach(() => {
  globalThis.localStorage.removeItem(MOCK_AUTH_KEY);
});

const call = (path: string, method = 'GET', body?: unknown) =>
  fetch(`${BASE}${path}`, {
    method,
    headers: { 'Content-Type': 'application/json' },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
const options = async () => (await (await call('/auth/options')).json()) as AuthOptions;

describe('mock auth: setup-local', () => {
  it('offers the setup screens `local` with no local sign-in, on a fresh instance', async () => {
    scenario('setup-local');
    expect(await options()).toMatchObject({
      setup: 'pending',
      admin_exists: false,
      local: true,
      local_sign_in: false,
    });
  });

  it('has no setup session until a code is exchanged, and POST /auth/setup/owner creates the owner', async () => {
    scenario('setup-local');
    expect((await call('/auth/setup/session')).status).toBe(400);
    endMockSession();
    const created = await call('/auth/setup/owner', 'POST', {});
    expect(created.status).toBe(200);
    expect(await created.json()).toEqual({ redirect: '/setup' });
    expect(currentMockSession()).toBeDefined();
    expect(mockState.setup).toMatchObject({ preset: 'local', presetApplied: false });
    expect(mockState.setup.setupState).toBe('pending');
  });
});

describe('mock auth: setup-remote', () => {
  it('reports local false', async () => {
    scenario('setup-remote');
    expect(await options()).toMatchObject({ setup: 'pending', admin_exists: false, local: false });
  });

  it('refuses the owner post with 403 not_local and creates nothing', async () => {
    scenario('setup-remote');
    endMockSession();
    const refused = await call('/auth/setup/owner', 'POST', {});
    expect(refused.status).toBe(403);
    expect(await refused.json()).toEqual({ error: 'not_local' });
    expect(currentMockSession()).toBeUndefined();
    expect(mockState.setup.preset).toBeNull();
  });

  it('asks for the code: no setup session and no admin until the code is exchanged', async () => {
    scenario('setup-remote');
    expect((await call('/auth/setup/session')).status).toBe(400);
    const early = await call('/auth/setup/admin', 'POST', {
      email: 'maya@wrapt.example',
      password: 'a-long-example-password',
      preset: 'personal',
    });
    expect(early.status).toBe(400);
    expect(await early.json()).toEqual({ error: 'invalid_or_expired' });
    expect(
      (await call('/auth/setup/exchange', 'POST', { token: 'expired-token-example' })).status,
    ).toBe(400);
    expect((await call('/auth/setup/session')).status).toBe(400);
    expect((await call('/auth/setup/exchange', 'POST', { token: 'wsetup_example' })).status).toBe(
      204,
    );
    expect((await call('/auth/setup/session')).status).toBe(204);
    const created = await call('/auth/setup/admin', 'POST', {
      email: 'maya@wrapt.example',
      password: 'a-long-example-password',
      preset: 'personal',
    });
    expect(created.status).toBe(200);
    expect(mockState.setup.preset).toBe('personal');
  });
});

describe('mock auth: local-owner', () => {
  it('offers local sign-in on a configured instance', async () => {
    scenario('local-owner');
    expect(await options()).toMatchObject({
      setup: 'complete',
      admin_exists: true,
      password: false,
      local: true,
      local_sign_in: true,
    });
  });

  it('signs the owner in and returns the validated return path', async () => {
    scenario('local-owner');
    endMockSession();
    const signedIn = await call('/auth/local/sign-in', 'POST', { return: '/inbox' });
    expect(await signedIn.json()).toEqual({ redirect: '/inbox' });
    expect(currentMockSession()).toBeDefined();
    endMockSession();
    const elsewhere = await call('/auth/local/sign-in', 'POST', { return: '//evil.example' });
    expect(await elsewhere.json()).toEqual({ redirect: '/' });
  });

  it('answers 404 outside the local-owner scenario', async () => {
    expect((await call('/auth/local/sign-in', 'POST', {})).status).toBe(404);
  });
});

describe('mock auth: wizard-local', () => {
  it('offers local sign-in while setup is still pending', async () => {
    scenario('wizard-local');
    expect(await options()).toMatchObject({
      setup: 'pending',
      admin_exists: true,
      password: false,
      local: true,
      local_sign_in: true,
    });
  });

  it('signs the owner in, and setup holds them in local mode', async () => {
    scenario('wizard-local');
    endMockSession();
    const signedIn = await call('/auth/local/sign-in', 'POST', { return: '/setup' });
    expect(await signedIn.json()).toEqual({ redirect: '/setup' });
    expect(currentMockSession()).toBeDefined();
    const boot = (await (await call('/api/v1/bootstrap')).json()) as { setup_pending?: boolean };
    expect(boot.setup_pending).toBe(true);
    const instance = (await (await call('/api/v1/admin/instance')).json()) as {
      local_mode: boolean;
    };
    expect(instance.local_mode).toBe(true);
  });
});

describe('mock auth: the other scenarios do not offer local', () => {
  it.each(['all', 'setup-first', 'wizard'])('%s', async (name) => {
    scenario(name);
    const read = await options();
    expect(read.local).toBeUndefined();
    expect(read.local_sign_in).toBeUndefined();
  });
});

describe('mock: single-user mode (admin-menu-groups plan D7)', () => {
  type Grant = { user_id: string; data_class: string; reason: string; expires_at: string | null };
  const instance = async () =>
    (await (await call('/api/v1/admin/instance')).json()) as {
      local_mode: boolean;
      single_user: boolean;
    };
  const grantsOf = async (userId: string) =>
    ((await (await call('/api/v1/admin/grants')).json()) as { items: Grant[] }).items.filter(
      (g) => g.user_id === userId,
    );

  it.each(['local-owner', 'wizard-local'])(
    '%s: single-user, and the owner holds every class through single_user grants',
    async (name) => {
      scenario(name);
      expect((await instance()).single_user).toBe(true);
      // Her three permanent seed grants count (plan D5); the missing classes get single_user grants.
      const owner = await grantsOf(maya);
      expect(owner.map((g) => g.data_class).sort()).toEqual(
        ['analytics.pii', 'crm.pii', 'recordings.private', 'revenue', 'secrets'].sort(),
      );
      expect(owner.every((g) => g.expires_at === null)).toBe(true);
      expect(
        owner
          .filter((g) => g.reason === 'single_user')
          .map((g) => g.data_class)
          .sort(),
      ).toEqual(['recordings.private', 'secrets']);
    },
  );

  it('replaces an expiring grant of the owner with a permanent one (plan D5)', async () => {
    scenario('local-owner');
    const revenue = mockState.grants.find((g) => g.user_id === maya && g.data_class === 'revenue');
    if (!revenue) throw new Error('no seed revenue grant');
    revenue.expires_at = new Date(Date.now() + 86_400_000).toISOString();
    const live = (await grantsOf(maya)).filter((g) => g.data_class === 'revenue');
    expect(live).toEqual([expect.objectContaining({ reason: 'single_user', expires_at: null })]);
    expect(revenue.revoked_at).not.toBeNull();
  });

  it('stays single-user after the account is created, while local mode ends', async () => {
    scenario('local-owner');
    mockState.setup.accountCreated = true;
    expect(await instance()).toMatchObject({ local_mode: false, single_user: true });
  });

  it.each(['all', 'wizard', 'google'])(
    '%s: not single-user, and no grant is added',
    async (name) => {
      scenario(name);
      expect((await instance()).single_user).toBe(false);
      expect((await grantsOf(maya)).some((g) => g.reason === 'single_user')).toBe(false);
    },
  );
});
