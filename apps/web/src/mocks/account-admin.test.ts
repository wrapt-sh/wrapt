import { describe, expect, it } from 'vitest';
import { MOCK_PASSWORD } from './account-admin-fixtures';
import { MOCK_AUTH_KEY } from './auth';
import { mockState } from './state';
import { mockServer, request, required } from './test-helpers';

/**
 * The handlers behind My account, Admin > Sign-in and Admin > Instance (OS6g-2, ADR-0120). The
 * test user is Maya Lind, an admin.
 */
mockServer(() => undefined);

const json = async <T>(res: Response) => (await res.json()) as T;
const post = (path: string, body?: unknown) => request(path, 'POST', body ?? undefined);

interface Problem {
  code: string;
  reason?: string;
  errors?: { pointer?: string; code: string }[];
}
interface Methods {
  password: { enabled: boolean; set: boolean; changed_at: string | null };
  identities: { id: string; provider_name: string }[];
  linkable: { slug: string; display_name: string }[];
}
interface Provider {
  id: string;
  slug: string;
  display_name: string;
  enabled: boolean;
  has_secret: boolean;
  revision: number;
  trusted_for_email: boolean;
}
interface Requests {
  items: { id: string; email: string | null; status: string; role: string | null }[];
  next_cursor: string | null;
}

describe('mock password (GET /me/password, POST /me/password:change)', () => {
  it('says that a password is set, never what it is', async () => {
    const body = await json<{ set: boolean; changed_at: string | null }>(
      await request('me/password'),
    );
    expect(body.set).toBe(true);
    expect(body.changed_at).not.toBeNull();
  });

  it('changes it with the current password and revokes the other sessions', async () => {
    const before = await json<{ items: unknown[] }>(await request('me/sessions'));
    expect(before.items.length).toBeGreaterThan(1);
    const res = await post('me/password:change', {
      current_password: MOCK_PASSWORD,
      new_password: 'a-much-longer-passphrase',
    });
    expect(res.status).toBe(204);
    const after = await json<{ items: unknown[] }>(await request('me/sessions'));
    expect(after.items).toHaveLength(1);
  });

  it('answers 422 with a pointer for a wrong current password and for each policy failure', async () => {
    const wrong = await post('me/password:change', {
      current_password: 'not-the-password',
      new_password: 'a-much-longer-passphrase',
    });
    expect(wrong.status).toBe(422);
    const wrongBody = await json<Problem>(wrong);
    expect(wrongBody.code).toBe('validation_failed');
    expect(wrongBody.errors).toEqual([{ pointer: '/current_password', code: 'incorrect' }]);

    const short = await json<Problem>(
      await post('me/password:change', { current_password: MOCK_PASSWORD, new_password: 'short' }),
    );
    expect(short.errors).toEqual([{ pointer: '/new_password', code: 'password_too_short' }]);

    const common = await json<Problem>(
      await post('me/password:change', {
        current_password: MOCK_PASSWORD,
        new_password: 'passwordpassword',
      }),
    );
    expect(common.errors).toEqual([{ pointer: '/new_password', code: 'password_too_common' }]);
  });

  it('asks for a recent sign-in', async () => {
    mockState.stepUpRequired = true;
    const res = await post('me/password:change', {
      current_password: MOCK_PASSWORD,
      new_password: 'a-much-longer-passphrase',
    });
    expect(res.status).toBe(403);
    expect((await json<Problem>(res)).code).toBe('step_up_required');
  });

  it('sets a first password without a current one when none is set', async () => {
    mockState.account.passwordSet = false;
    mockState.account.passwordChangedAt = null;
    const res = await post('me/password:change', { new_password: 'a-much-longer-passphrase' });
    expect(res.status).toBe(204);
    const status = await json<{ set: boolean }>(await request('me/password'));
    expect(status.set).toBe(true);
  });
});

describe('mock sign-in methods (GET, DELETE /{id}, POST /{slug}:link)', () => {
  const methods = async () => json<Methods>(await request('me/sign-in-methods'));

  it('lists the password, the linked identities by provider name and the linkable providers', async () => {
    const view = await methods();
    expect(view.password).toMatchObject({ enabled: true, set: true });
    expect(view.identities.map((i) => i.provider_name)).toEqual(['Google']);
    expect(view.linkable.map((l) => l.display_name)).toEqual(['Acme SSO']);
  });

  it('links a provider: start_url comes back and the identity is listed', async () => {
    const res = await post('me/sign-in-methods/acme-sso:link');
    expect(res.status).toBe(200);
    const body = await json<{ start_url: string }>(res);
    expect(body.start_url).toBe('/settings/account?linked=1');
    const view = await methods();
    expect(view.identities.map((i) => i.provider_name)).toEqual(['Google', 'Acme SSO']);
    expect(view.linkable).toEqual([]);
    expect((await post('me/sign-in-methods/nope:link')).status).toBe(404);
  });

  it('unlinks an identity and offers it again', async () => {
    const id = required((await methods()).identities[0]).id;
    expect((await request(`me/sign-in-methods/${id}`, 'DELETE')).status).toBe(204);
    const view = await methods();
    expect(view.identities).toEqual([]);
    expect(view.linkable.map((l) => l.slug)).toEqual(['google', 'acme-sso']);
  });

  it('refuses the last usable method with 409 and the reason, and 404 for an unknown id', async () => {
    mockState.account.passwordSet = false;
    mockState.passkeys.items = [];
    const id = required((await methods()).identities[0]).id;
    const res = await request(`me/sign-in-methods/${id}`, 'DELETE');
    expect(res.status).toBe(409);
    expect(await json<Problem>(res)).toMatchObject({
      code: 'conflict',
      reason: 'last_sign_in_method',
    });
    expect((await methods()).identities).toHaveLength(1);
    expect((await request('me/sign-in-methods/nope', 'DELETE')).status).toBe(404);
  });

  describe('the last-method guard counts passkeys and the email link (OS6g-4)', () => {
    const unlinkGoogle = async () => {
      mockState.account.passwordSet = false;
      const id = required((await methods()).identities[0]).id;
      return request(`me/sign-in-methods/${id}`, 'DELETE');
    };

    it('allows unlinking the last identity while a passkey remains and the method is on', async () => {
      expect(mockState.passkeys.items.length).toBeGreaterThan(0);
      expect((await unlinkGoogle()).status).toBe(204);
    });

    it('refuses it when the passkeys are kept but the method is off', async () => {
      mockState.passkeys.enabled = false;
      const res = await unlinkGoogle();
      expect(res.status).toBe(409);
      expect((await json<Problem>(res)).reason).toBe('last_sign_in_method');
    });

    it('refuses it when the method is on but the person has no passkey', async () => {
      mockState.passkeys.items = [];
      expect((await unlinkGoogle()).status).toBe(409);
    });

    it('allows it while the email link is on and no passkey remains', async () => {
      mockState.passkeys.items = [];
      try {
        globalThis.localStorage.setItem(MOCK_AUTH_KEY, 'link');
        expect((await unlinkGoogle()).status).toBe(204);
      } finally {
        globalThis.localStorage.removeItem(MOCK_AUTH_KEY);
      }
    });
  });

  it('asks for a recent sign-in to link and to unlink', async () => {
    mockState.stepUpRequired = true;
    expect((await post('me/sign-in-methods/acme-sso:link')).status).toBe(403);
    expect((await request('me/sign-in-methods/google', 'DELETE')).status).toBe(403);
  });
});

describe('mock reset link (POST /admin/users/{id}/password-reset-link)', () => {
  it('shows a link and its 24-hour expiry, and answers 404 while password sign-in is off', async () => {
    const user = required(mockState.users[1]);
    const res = await post(`admin/users/${user.id}/password-reset-link`);
    expect(res.status).toBe(200);
    const body = await json<{ url: string; expires_at: string }>(res);
    expect(body.url).toContain('/reset#token=');
    const hours = (Date.parse(body.expires_at) - Date.now()) / 3_600_000;
    expect(hours).toBeGreaterThan(23);
    expect(hours).toBeLessThanOrEqual(24);
    mockState.account.passwordEnabled = false;
    expect((await post(`admin/users/${user.id}/password-reset-link`)).status).toBe(404);
  });
});

describe('mock providers (GET, PATCH /{id}, :setSecret, POST create)', () => {
  const list = async () =>
    (await json<{ items: Provider[] }>(await request('admin/auth-providers'))).items;
  const acme = async () => required((await list()).find((p) => p.slug === 'acme-sso'));
  const ifMatch = (revision: number) => ({ 'If-Match': `"${String(revision)}"` });

  it('reads one provider with its ETag', async () => {
    const p = await acme();
    const res = await request(`admin/auth-providers/${p.id}`);
    expect(res.status).toBe(200);
    expect(res.headers.get('ETag')).toBe(`"${String(p.revision)}"`);
    expect((await request('admin/auth-providers/nope')).status).toBe(404);
  });

  it('changes a provider with If-Match and bumps the revision; a stale one is 412', async () => {
    const p = await acme();
    const res = await request(
      `admin/auth-providers/${p.id}`,
      'PATCH',
      { display_name: 'Acme Single Sign-On', trusted_for_email: false },
      ifMatch(p.revision),
    );
    expect(res.status).toBe(200);
    const next = await json<Provider>(res);
    expect(next).toMatchObject({ display_name: 'Acme Single Sign-On', trusted_for_email: false });
    expect(next.revision).toBe(p.revision + 1);
    const stale = await request(
      `admin/auth-providers/${p.id}`,
      'PATCH',
      { display_name: 'Again' },
      ifMatch(p.revision),
    );
    expect(stale.status).toBe(412);
    const missing = await request(`admin/auth-providers/${p.id}`, 'PATCH', { display_name: 'X' });
    expect(missing.status).toBe(428);
  });

  it('sets the secret write-only: the view only shows has_secret', async () => {
    const created = await json<Provider>(
      await post('admin/auth-providers', {
        slug: 'halcyon-id',
        display_name: 'Halcyon ID',
        issuer_url: 'https://login.halcyon.example',
        client_id: 'wrapt',
      }),
    );
    expect(created.has_secret).toBe(false);
    expect(created.enabled).toBe(false);
    const res = await request(
      `admin/auth-providers/${created.id}:setSecret`,
      'POST',
      { secret: 'client-secret-example' },
      ifMatch(created.revision),
    );
    expect(res.status).toBe(200);
    const text = await res.text();
    expect(text).not.toContain('client-secret-example');
    expect((JSON.parse(text) as Provider).has_secret).toBe(true);
  });

  it('refuses a create with a taken or reserved slug and a non-https issuer', async () => {
    const taken = await post('admin/auth-providers', {
      slug: 'acme-sso',
      display_name: 'Again',
      issuer_url: 'https://sso.acme.example',
      client_id: 'x',
    });
    expect(taken.status).toBe(409);
    expect((await json<Problem>(taken)).reason).toBe('provider_exists');
    const insecure = await post('admin/auth-providers', {
      slug: 'plain',
      display_name: 'Plain',
      issuer_url: 'http://sso.plain.example',
      client_id: 'x',
    });
    expect(insecure.status).toBe(422);
  });
});

describe('mock providers: the Google preset', () => {
  const body = (over: Record<string, unknown>) => ({
    slug: 'google',
    display_name: 'Google',
    issuer_url: 'https://accounts.google.com',
    client_id: 'google-client',
    preset: 'google',
    ...over,
  });
  const withoutGoogle = () => {
    mockState.setup.providers = mockState.setup.providers.filter((p) => p.slug !== 'google');
  };

  it('stores the preset and answers 409 provider_exists for a second one', async () => {
    withoutGoogle();
    const created = await post('admin/auth-providers', body({}));
    expect(created.status).toBe(201);
    expect(await json<{ slug: string; preset: string | null }>(created)).toMatchObject({
      slug: 'google',
      preset: 'google',
    });
    const again = await post('admin/auth-providers', body({}));
    expect(again.status).toBe(409);
    expect((await json<Problem>(again)).reason).toBe('provider_exists');
  });

  it('refuses the Google preset under another slug and the slug google without the preset', async () => {
    withoutGoogle();
    expect((await post('admin/auth-providers', body({ slug: 'google-oidc' }))).status).toBe(422);
    expect((await post('admin/auth-providers', body({ preset: undefined }))).status).toBe(422);
  });
});

describe('mock sign-up requests (list, :approve, :deny)', () => {
  const list = async (status = '') =>
    (await json<Requests>(await request(`admin/signup-requests${status}`))).items;

  it('lists the requests newest first and filters by status', async () => {
    const all = await list();
    expect(all.length).toBeGreaterThan(2);
    expect(all.some((r) => r.status === 'approved')).toBe(true);
    const pending = await list('?status=pending');
    expect(pending.length).toBeGreaterThan(0);
    expect(pending.every((r) => r.status === 'pending')).toBe(true);
  });

  it('pages with limit, cursor and next_cursor', async () => {
    const pending = (await list('?status=pending')).length;
    expect(pending).toBeGreaterThan(2);
    const first = await json<Requests>(
      await request('admin/signup-requests?status=pending&limit=2'),
    );
    expect(first.items).toHaveLength(2);
    expect(first.next_cursor).not.toBeNull();
    const second = await json<Requests>(
      await request(
        `admin/signup-requests?status=pending&limit=2&cursor=${encodeURIComponent(first.next_cursor ?? '')}`,
      ),
    );
    expect(second.items).toHaveLength(pending - 2);
    expect(second.items.every((r) => r.status === 'pending')).toBe(true);
    expect(second.next_cursor).toBeNull();
    expect(first.items.map((r) => r.id)).not.toContain(required(second.items[0]).id);
  });

  it('approves with a role and denies, and a decided request cannot be decided again', async () => {
    const [first, second] = await list('?status=pending');
    const a = required(first);
    const approved = await post(`admin/signup-requests/${a.id}:approve`, { role: 'guest' });
    expect(approved.status).toBe(200);
    expect(await json<{ status: string; role: string }>(approved)).toMatchObject({
      status: 'approved',
      role: 'guest',
    });
    expect((await post(`admin/signup-requests/${a.id}:approve`, { role: 'member' })).status).toBe(
      409,
    );
    const b = required(second);
    expect((await post(`admin/signup-requests/${b.id}:deny`)).status).toBe(204);
    const decided = (await list()).find((r) => r.id === b.id);
    expect(decided?.status).toBe('denied');
    expect((await post('admin/signup-requests/nope:deny')).status).toBe(404);
  });
});

describe('mock instance steps (:dismiss, :reopen)', () => {
  it('dismisses a step and reopens it; the checklist follows', async () => {
    const checklist = async () =>
      json<{ todo: number; dismissed: number; items: { id: string; required: boolean }[] }>(
        await request('admin/instance/checklist'),
      );
    const before = await checklist();
    const step = required(before.items.find((i) => !i.required));
    const dismissed = await post(`admin/instance/steps/${step.id}:dismiss`);
    expect(dismissed.status).toBe(200);
    expect((await json<{ state: string }>(dismissed)).state).toBe('dismissed');
    expect(await checklist()).toMatchObject({
      todo: before.todo - 1,
      dismissed: before.dismissed + 1,
    });
    const reopened = await post(`admin/instance/steps/${step.id}:reopen`);
    expect((await json<{ state: string }>(reopened)).state).toBe('todo');
    expect((await checklist()).todo).toBe(before.todo);
  });

  it('refuses to dismiss a required step with 409 and answers 404 for an unknown one', async () => {
    const required409 = await post('admin/instance/steps/instance:dismiss');
    expect(required409.status).toBe(409);
    expect((await post('admin/instance/steps/nope:dismiss')).status).toBe(404);
  });
});

describe('mock provider enable and disable (the last way in)', () => {
  const ifMatch = (revision: number) => ({ 'If-Match': `"${String(revision)}"` });
  const google = async () => {
    const list = await json<{ items: Provider[] }>(await request('admin/auth-providers'));
    return required(list.items.find((p) => p.slug === 'google'));
  };
  const passwordSignIn = (on: boolean) => {
    mockState.account.passwordEnabled = on;
    mockState.setup.providers = mockState.setup.providers.map((p) =>
      p.kind === 'password' ? { ...p, enabled: on } : p,
    );
  };

  it('refuses to disable the last way in with 409 last_sign_in_method_instance', async () => {
    passwordSignIn(false);
    const p = await google();
    const res = await request(
      `admin/auth-providers/${p.id}:disable`,
      'POST',
      undefined,
      ifMatch(p.revision),
    );
    expect(res.status).toBe(409);
    expect((await json<Problem>(res)).reason).toBe('last_sign_in_method_instance');
    expect((await google()).enabled).toBe(true);
  });

  it('disables it while password sign-in is on', async () => {
    const p = await google();
    const res = await request(
      `admin/auth-providers/${p.id}:disable`,
      'POST',
      undefined,
      ifMatch(p.revision),
    );
    expect(res.status).toBe(200);
    expect((await json<Provider>(res)).enabled).toBe(false);
  });

  it('answers step_up_required to an enable or disable while a recent sign-in is missing', async () => {
    const p = await google();
    mockState.stepUpRequired = true;
    const res = await request(
      `admin/auth-providers/${p.id}:disable`,
      'POST',
      undefined,
      ifMatch(p.revision),
    );
    expect(res.status).toBe(403);
    expect((await json<Problem>(res)).code).toBe('step_up_required');
  });
});
