import type {
  CreateInviteResponse,
  InvitePreview,
  InviteRetry,
  InviteView,
  OnboardingView,
  ResendInviteResponse,
} from '@wrapt/api-client/platform';
import { describe, expect, it } from 'vitest';
import { MOCK_PENDING_USER_ID } from './fixtures';
import {
  resetMockIntegrations,
  setMockCatalogConfigured,
  setMockConnectionStatus,
} from './integrations';
import { MOCK_TOKENS } from './onboarding-fixtures';
import { setMockEmailEnabled, setMockInviteRetry, setMockStepPolicy } from './onboarding';
import { endMockSession, mockState, startMockSession } from './state';
import { BASE, maya, mockServer, request, required, tom } from './test-helpers';

mockServer(() => {
  resetMockIntegrations();
});

const priya = MOCK_PENDING_USER_ID;
const LENA = '0192f3a0-0000-7000-8000-00000000e001';
const OMAR = '0192f3a0-0000-7000-8000-00000000e002';

interface Problem {
  code: string;
  status: number;
  missing?: string[];
  state?: string;
}
const problemOf = async (res: Response) => (await res.json()) as Problem;
const post = (path: string, body?: unknown) => request(path, 'POST', body ?? undefined);
const create = async (emails: string[], role = 'member', extra: object = {}) => {
  const res = await post('admin/invites', { emails, role, ...extra });
  expect(res.status).toBe(200);
  return (await res.json()) as CreateInviteResponse;
};
const invites = async (state = '') =>
  ((await (await request(`admin/invites${state}`)).json()) as { items: InviteView[] }).items;
/** The unauthenticated `/auth/invite/*` endpoints (no CSRF header, no session needed). */
const auth = (path: string, method = 'POST', body?: unknown) =>
  fetch(`${BASE}/auth/invite/${path}`, {
    method,
    headers: { 'Content-Type': 'application/json' },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
const onboarding = async () => (await (await request('onboarding')).json()) as OnboardingView;
const stepOf = (view: OnboardingView, id: string) => view.steps.find((s) => s.id === id);
const connectGoogle = () =>
  post('integrations/connections:connect', { provider: 'google', scope_kind: 'user' });
const connectAcme = () =>
  post('integrations/connections:connect', {
    provider: 'acme',
    scope_kind: 'user',
    config: { base_url: 'https://acme.example' },
    secrets: { token: 'acm_example_key' },
  });

describe('mock onboarding: create invites (ADR-0109 section 2)', () => {
  it('answers per email in the ADR order, lowercased, without all-or-nothing', async () => {
    const answer = await create([
      '  New.Person@Wrapt.example ',
      'not-an-email',
      'someone@other.example',
      'gwen@wrapt.example',
      'lena.brandt@wrapt.example',
      'omar.said@wrapt.example',
      'new.person@wrapt.example',
    ]);
    expect(answer.email_enabled).toBe(true);
    expect(answer.results.map((r) => [r.email, r.outcome])).toEqual([
      ['new.person@wrapt.example', 'invited'],
      ['not-an-email', 'invalid_email'],
      ['someone@other.example', 'invalid_domain'],
      ['gwen@wrapt.example', 'already_a_user'],
      ['lena.brandt@wrapt.example', 'invite_pending'],
      ['omar.said@wrapt.example', 'invited'],
      // A later duplicate in the same request counts as pending.
      ['new.person@wrapt.example', 'invite_pending'],
    ]);
    const first = required(answer.results[0]);
    expect(first.invite).toMatchObject({
      email: 'new.person@wrapt.example',
      role: 'member',
      state: 'pending',
      revoke_reason: null,
      invited_by: { name: 'Maya Lind' },
      delivery: 'email',
    });
    expect(first.email_status).toBe('sent');
    expect(first.link).toMatch(/^https:\/\/wrapt\.example\/invite#hrn_inv_[A-Za-z0-9_-]+$/);
    expect(required(answer.results[1]).invite).toBeUndefined();
    expect(required(answer.results[1]).link).toBeUndefined();
  });

  it('closes an expired invite with revoke_reason expired and replaces it', async () => {
    await create(['omar.said@wrapt.example']);
    const revoked = (await invites('?state=revoked')).find((i) => i.id === OMAR);
    expect(revoked).toMatchObject({ state: 'revoked', revoke_reason: 'expired' });
    const pending = await invites('?state=pending');
    expect(pending.filter((i) => i.email === 'omar.said@wrapt.example')).toHaveLength(1);
  });

  it('applies the domain rule to members and admins only', async () => {
    const guest = await create(['ines.duarte@partner.example'], 'guest');
    expect(guest.results[0]?.outcome).toBe('invited');
    const admin = await create(['ada@other.example'], 'admin');
    expect(admin.results[0]?.outcome).toBe('invalid_domain');
  });

  it('expires an invite after 24 hours', async () => {
    const answer = await create(['expiry.check@wrapt.example']);
    const invite = required(answer.results[0]?.invite);
    const lifetime = Date.parse(invite.expires_at) - Date.parse(invite.created_at);
    expect(lifetime).toBe(24 * 3_600_000);
    const stored = required(mockState.onboarding.invites.find((i) => i.id === invite.id));
    stored.expires_at = new Date(Date.now() - 1000).toISOString();
    expect((await invites('?state=expired')).map((i) => i.id)).toContain(invite.id);
    expect((await invites('?state=pending')).map((i) => i.id)).not.toContain(invite.id);
  });

  it('does not send email when asked not to, or when mail is not configured', async () => {
    const link = await create(['no.mail@wrapt.example'], 'member', { send_email: false });
    expect(link.results[0]).toMatchObject({ email_status: 'not_requested' });
    expect(link.results[0]?.invite?.delivery).toBe('link');
    setMockEmailEnabled(false);
    const none = await create(['no.mail.either@wrapt.example']);
    expect(none.email_enabled).toBe(false);
    expect(none.results[0]?.email_status).toBe('not_requested');
  });

  it('refuses zero or more than 50 addresses, a non-admin and a missing step-up', async () => {
    expect((await post('admin/invites', { emails: [], role: 'member' })).status).toBe(422);
    const many = Array.from({ length: 51 }, (_, i) => `p${String(i)}@wrapt.example`);
    const tooMany = await post('admin/invites', { emails: many, role: 'member' });
    expect(tooMany.status).toBe(422);
    expect((await problemOf(tooMany)).code).toBe('validation_failed');
    mockState.stepUpRequired = true;
    const stepUp = await post('admin/invites', { emails: ['a@wrapt.example'], role: 'admin' });
    expect(stepUp.status).toBe(403);
    expect((await problemOf(stepUp)).code).toBe('step_up_required');
    mockState.stepUpRequired = false;
    startMockSession(tom);
    expect(
      (await post('admin/invites', { emails: ['a@wrapt.example'], role: 'member' })).status,
    ).toBe(403);
    expect((await request('admin/invites')).status).toBe(403);
  });

  it('mints a hrn_inv_ token that is shown only in the create answer', async () => {
    const answer = await create(['once.only@wrapt.example']);
    const link = required(answer.results[0]?.link);
    const token = link.split('#')[1] ?? '';
    expect(token.startsWith('hrn_inv_')).toBe(true);
    const preview = (await (await auth('preview', 'POST', { token })).json()) as InvitePreview;
    expect(preview).toMatchObject({ state: 'pending', email: 'once.only@wrapt.example' });
    const rows = await invites();
    expect(JSON.stringify(rows)).not.toContain(token);
    expect(rows.every((row) => !('token' in row))).toBe(true);
  });
});

describe('mock onboarding: list, resend, revoke', () => {
  it('lists newest first and filters by state', async () => {
    await create(['newest@wrapt.example']);
    const all = await invites();
    expect(all[0]?.email).toBe('newest@wrapt.example');
    expect((await invites('?state=pending')).map((i) => i.email)).toEqual([
      'newest@wrapt.example',
      'lena.brandt@wrapt.example',
    ]);
    expect((await invites('?state=expired')).map((i) => i.email)).toEqual([
      'omar.said@wrapt.example',
    ]);
    const bad = await request('admin/invites?state=nope');
    expect(bad.status).toBe(422);
  });

  it('seeds Lena (pending, 19 hours left) and Omar (expired)', async () => {
    const lena = required((await invites()).find((i) => i.id === LENA));
    expect(lena).toMatchObject({ email: 'lena.brandt@wrapt.example', state: 'pending' });
    const left = (Date.parse(lena.expires_at) - Date.now()) / 3_600_000;
    expect(left).toBeGreaterThan(18.9);
    expect(left).toBeLessThanOrEqual(19);
    expect(required((await invites()).find((i) => i.id === OMAR)).state).toBe('expired');
  });

  it('resend voids the old invite and shows the new link once', async () => {
    const res = await post(`admin/invites/${LENA}:resend`, {});
    expect(res.status).toBe(200);
    const answer = (await res.json()) as ResendInviteResponse;
    expect(answer.invite).toMatchObject({
      email: 'lena.brandt@wrapt.example',
      state: 'pending',
    });
    expect(answer.invite.id).not.toBe(LENA);
    expect(answer.link).toMatch(/^https:\/\/wrapt\.example\/invite#hrn_inv_/);
    expect(answer.email_status).toBe('sent');
    const old = required((await invites('?state=revoked')).find((i) => i.id === LENA));
    expect(old.revoke_reason).toBe('resent');
    const oldPreview = (await (
      await auth('preview', 'POST', { token: MOCK_TOKENS.member })
    ).json()) as InvitePreview;
    expect(oldPreview.state).toBe('revoked');
    const fresh = (await (
      await auth('preview', 'POST', { token: answer.link.split('#')[1] })
    ).json()) as InvitePreview;
    expect(fresh.state).toBe('pending');
  });

  it('resends an expired invite, honours send_email false, refuses closed invites', async () => {
    const res = await post(`admin/invites/${OMAR}:resend`, { send_email: false });
    expect(((await res.json()) as ResendInviteResponse).email_status).toBe('not_requested');
    expect((await post(`admin/invites/${OMAR}:resend`, {})).status).toBe(409);
    expect((await post(`admin/invites/${LENA}:resend`)).status).toBe(200);
    expect((await post(`admin/invites/${LENA}:resend`)).status).toBe(409);
    expect((await post('admin/invites/0192f3a0-0000-7000-8000-00000000ffff:resend')).status).toBe(
      404,
    );
  });

  it('revokes a pending invite once', async () => {
    const res = await post(`admin/invites/${LENA}:revoke`);
    expect(res.status).toBe(200);
    expect(await res.json()).toMatchObject({
      id: LENA,
      state: 'revoked',
      revoke_reason: 'revoked',
    });
    expect((await post(`admin/invites/${LENA}:revoke`)).status).toBe(409);
    expect((await post('admin/invites/0192f3a0-0000-7000-8000-00000000ffff:revoke')).status).toBe(
      404,
    );
  });

  it('lists the admin users in pages, as the server does', async () => {
    const everyone = mockState.users.map((u) => u.id);
    const read = async (query: string) =>
      (await (await request(`admin/users${query}`)).json()) as {
        items: { id: string }[];
        next_cursor: string | null;
      };
    const whole = await read('');
    expect(whole.items.map((u) => u.id)).toEqual(everyone);
    expect(whole.next_cursor).toBeNull();
    const first = await read('?limit=5');
    const second = await read(`?limit=5&cursor=${required(first.next_cursor)}`);
    expect([...first.items, ...second.items].map((u) => u.id)).toEqual(everyone);
    expect(first.items).toHaveLength(5);
    expect(second.next_cursor).toBeNull();
    const [person] = mockState.users;
    mockState.users = Array.from({ length: 51 }, (_, i) => ({
      ...required(person),
      ...(i === 0 ? {} : { id: `person-${String(i)}` }),
    }));
    expect((await read('')).items).toHaveLength(50);
    for (const query of ['limit=0', 'limit=201', 'limit=x', 'cursor=other', 'sort=id'])
      expect((await request(`admin/users?${query}`)).status).toBe(400);
  });

  it('shows onboarding and invited_by on the admin user rows', async () => {
    const rows = (
      (await (await request('admin/users')).json()) as {
        items: {
          id: string;
          display_name: string;
          onboarding: {
            state: string;
            needs_attention: boolean;
            steps_done: number | null;
            steps_total: number | null;
          };
          invited_by: { name: string } | null;
        }[];
      }
    ).items;
    const by = (name: string) => required(rows.find((r) => r.display_name === name));
    expect(by('Maya Lind').onboarding.state).toBe('done');
    expect(by('Gwen Hart').onboarding.state).toBe('not_required');
    expect(by('Ines Moreau').onboarding).toMatchObject({ state: 'done', needs_attention: true });
    expect(by('Omar Haddad').onboarding.state).toBe('done');
    expect(by('Priya Rao').onboarding).toMatchObject({
      state: 'pending',
      steps_done: 0,
      steps_total: 2,
    });
    expect(by('Maya Lind').onboarding.steps_total).toBeNull();
    expect(by('Tom Becker').invited_by).toEqual({ id: maya, name: 'Maya Lind' });
  });
});

describe('mock onboarding: sign-in endpoints', () => {
  it('previews each seed token', async () => {
    const preview = async (token: string) => {
      const res = await auth('preview', 'POST', { token });
      return { status: res.status, body: (await res.json()) as InvitePreview };
    };
    const member = await preview(MOCK_TOKENS.member);
    expect(member.body).toMatchObject({
      state: 'pending',
      email: 'lena.brandt@wrapt.example',
      role: 'member',
      invited_by_name: 'Maya Lind',
    });
    expect((await preview(MOCK_TOKENS.guest)).body).toMatchObject({
      state: 'pending',
      role: 'guest',
      email: 'ines.duarte@partner.example',
    });
    expect((await preview(MOCK_TOKENS.expired)).body.state).toBe('expired');
    expect((await preview(MOCK_TOKENS.used)).body.state).toBe('redeemed');
    expect((await preview(MOCK_TOKENS.revoked)).body.state).toBe('revoked');
  });

  it('answers 404 for an unknown or malformed token, and needs no session', async () => {
    endMockSession();
    for (const token of ['hrn_inv_mock_unknown', 'garbage', '']) {
      const res = await auth('preview', 'POST', { token });
      expect(res.status).toBe(404);
      expect((await problemOf(res)).code).toBe('not_found');
    }
    expect((await auth('preview', 'POST', {})).status).toBe(404);
  });

  it('starts sign-in for a pending invite with an authorization_url', async () => {
    const res = await auth('start', 'POST', { token: MOCK_TOKENS.member });
    expect(res.status).toBe(200);
    const body = (await res.json()) as { authorization_url: string };
    expect(typeof body.authorization_url).toBe('string');
    expect(body.authorization_url).toContain('/auth/login');
    expect(body.authorization_url).not.toContain('select_account');
  });

  it('refuses start for a non-pending token with 409 and the state, 404 for unknown', async () => {
    for (const [token, state] of [
      [MOCK_TOKENS.expired, 'expired'],
      [MOCK_TOKENS.used, 'redeemed'],
      [MOCK_TOKENS.revoked, 'revoked'],
    ] as const) {
      const res = await auth('start', 'POST', { token });
      expect(res.status).toBe(409);
      expect(await problemOf(res)).toMatchObject({ code: 'conflict', state });
    }
    expect((await auth('start', 'POST', { token: 'hrn_inv_mock_unknown' })).status).toBe(404);
  });

  it('retries from the cookie flag: 404 without it, select_account with it', async () => {
    expect((await auth('retry', 'GET')).status).toBe(404);
    expect((await auth('start', 'POST', {})).status).toBe(404);
    const retry: InviteRetry = {
      state: 'pending',
      email: 'lena.brandt@wrapt.example',
      role: 'member',
      invited_by_name: 'Maya Lind',
    };
    setMockInviteRetry(retry);
    const got = await auth('retry', 'GET');
    expect(got.status).toBe(200);
    expect(await got.json()).toEqual(retry);
    const start = await auth('start', 'POST', {});
    expect(start.status).toBe(200);
    expect(((await start.json()) as { authorization_url: string }).authorization_url).toContain(
      'prompt=select_account',
    );
    setMockInviteRetry(null);
    expect((await auth('retry', 'GET')).status).toBe(404);
  });
});

describe('mock onboarding: the checklist', () => {
  it('lists the steps from the mock connections, in order, with the optional email, Granola and GitHub steps', async () => {
    startMockSession(priya);
    const view = await onboarding();
    expect(view).toMatchObject({ state: 'pending', required: true, can_complete: false });
    expect(view.steps.map((s) => [s.id, s.required, s.status])).toEqual([
      ['google', true, 'todo'],
      ['email', false, 'todo'],
      ['acme', true, 'todo'],
      ['granola', false, 'todo'],
      ['github', false, 'todo'],
    ]);
    expect(view.steps[0]).toMatchObject({ account: null, connection_id: null, reason: null });
  });

  it('carries the Acme step copy and the wait for Google in the step view, and none on Google', async () => {
    startMockSession(priya);
    const view = await onboarding();
    expect(stepOf(view, 'acme')).toMatchObject({
      title: 'Add your personal Acme key',
      description: 'Your agent threads use this key to read and write Acme as you.',
      provider_name: 'Acme',
      action_label: 'Add your Acme key',
      hint: 'You enter the base URL and a token. The token is write-only: Wrapt never shows it back.',
      waits_for: 'google',
      icon: 'key',
    });
    expect(stepOf(view, 'google')).not.toHaveProperty('waits_for');
    expect(stepOf(view, 'google')).not.toHaveProperty('icon');
  });

  it('turns steps connected from the connections the person makes, and can_complete follows', async () => {
    startMockSession(priya);
    expect((await connectGoogle()).status).toBe(202);
    let view = await onboarding();
    expect(view.steps[0]).toMatchObject({ status: 'connected' });
    expect(view.steps[0]?.account).toBeTruthy();
    expect(view.steps[0]?.connection_id).toBeTruthy();
    expect(view.can_complete).toBe(false);
    expect((await connectAcme()).status).toBe(200);
    view = await onboarding();
    expect(stepOf(view, 'acme')).toMatchObject({ status: 'connected' });
    expect(view.can_complete).toBe(true);
  });

  it('does not count someone else’s connections', async () => {
    startMockSession(tom);
    await connectGoogle();
    startMockSession(priya);
    expect((await onboarding()).steps[0]?.status).toBe('todo');
  });

  it('shows needs_reconnect when the connection needs reauth', async () => {
    startMockSession(priya);
    await connectGoogle();
    const id = required((await onboarding()).steps[0]?.connection_id);
    setMockConnectionStatus(id, 'needs_reauth');
    const view = await onboarding();
    expect(view.steps[0]?.status).toBe('needs_reconnect');
    expect(view.can_complete).toBe(false);
  });

  it('marks a provider that is not configured unavailable and not required', async () => {
    startMockSession(priya);
    setMockCatalogConfigured('google', false);
    const view = await onboarding();
    expect(view.steps[0]).toMatchObject({ id: 'google', status: 'unavailable', required: false });
    expect(view.can_complete).toBe(false);
    await connectAcme();
    const after = await onboarding();
    expect(after.can_complete).toBe(true);
    expect((await post('onboarding:complete')).status).toBe(200);
  });

  it('leaves the optional GitHub step out when the server has no GitHub app', async () => {
    startMockSession(priya);
    setMockCatalogConfigured('github_user', false);
    expect((await onboarding()).steps.map((s) => s.id)).toEqual([
      'google',
      'email',
      'acme',
      'granola',
    ]);
  });

  it('turns the GitHub step connected with the login, and never blocks can_complete', async () => {
    startMockSession(priya);
    const res = await post('integrations/connections:connect', {
      provider: 'github_user',
      scope_kind: 'user',
    });
    expect(res.status).toBe(202);
    const view = await onboarding();
    expect(stepOf(view, 'github')).toMatchObject({
      id: 'github',
      required: false,
      status: 'connected',
      account: 'priya-rao-example',
    });
    expect(stepOf(view, 'github')?.connection_id).toBeTruthy();
    expect(view.can_complete).toBe(false);
    await connectGoogle();
    await connectAcme();
    expect((await onboarding()).can_complete).toBe(true);
  });

  it('refuses :complete with 409 onboarding_incomplete and the missing ids', async () => {
    startMockSession(priya);
    const res = await post('onboarding:complete');
    expect(res.status).toBe(409);
    expect(await problemOf(res)).toMatchObject({
      code: 'onboarding_incomplete',
      missing: ['google', 'acme'],
    });
    await connectGoogle();
    expect((await problemOf(await post('onboarding:complete'))).missing).toEqual(['acme']);
  });

  it('completes: state done, bootstrap and me say so, the gate lifts, and it is idempotent', async () => {
    startMockSession(priya);
    await connectGoogle();
    await connectAcme();
    const res = await post('onboarding:complete');
    expect(res.status).toBe(200);
    expect(((await res.json()) as OnboardingView).state).toBe('done');
    const bootstrap = (await (await request('bootstrap')).json()) as {
      onboarding: { state: string };
    };
    expect(bootstrap.onboarding.state).toBe('done');
    const me = (await (await request('me')).json()) as { onboarding: { state: string } };
    expect(me.onboarding.state).toBe('done');
    expect((await request('me/tokens')).status).toBe(200);
    expect((await post('onboarding:complete')).status).toBe(200);
  });

  it('carries the registry fields and the policy on every step', async () => {
    startMockSession(priya);
    const view = await onboarding();
    expect(stepOf(view, 'google')).toMatchObject({
      owner: 'core',
      kind: 'connection',
      provider: 'google',
      policy: 'required',
      required: true,
    });
    expect(stepOf(view, 'granola')).toMatchObject({
      kind: 'self_report',
      provider: null,
      policy: 'optional',
      required: false,
    });
  });

  it('hides an off step and does not require an optional one', async () => {
    startMockSession(priya);
    setMockStepPolicy('acme', 'off');
    setMockStepPolicy('google', 'optional');
    await connectGoogle();
    const view = await onboarding();
    expect(view.steps.map((s) => s.id)).not.toContain('acme');
    expect(stepOf(view, 'google')).toMatchObject({ policy: 'optional', required: false });
    expect(view.can_complete).toBe(true);
    expect((await post('onboarding:complete')).status).toBe(200);
  });

  it('lets a person finish with nothing required and nothing done', async () => {
    startMockSession(priya);
    setMockStepPolicy('google', 'optional');
    setMockStepPolicy('acme', 'optional');
    expect((await onboarding()).can_complete).toBe(true);
  });

  it('ticks and unticks Granola; other ids are a validation error', async () => {
    startMockSession(priya);
    let res = await post('onboarding/steps/granola:tick', { done: true });
    expect(res.status).toBe(200);
    expect(((await res.json()) as OnboardingView).steps[3]).toMatchObject({
      id: 'granola',
      status: 'done',
      required: false,
    });
    res = await post('onboarding/steps/granola:tick', { done: false });
    expect(((await res.json()) as OnboardingView).steps[3]?.status).toBe('todo');
    res = await post('onboarding/steps/granola:tick', {});
    expect(((await res.json()) as OnboardingView).steps[3]?.status).toBe('done');
    res = await post('onboarding/steps/google:tick', { done: true });
    expect(res.status).toBe(422);
    expect((await problemOf(res)).code).toBe('validation_failed');
  });

  it('puts onboarding.state on bootstrap and me: done by default, pending for Priya', async () => {
    const mayaBoot = (await (await request('bootstrap')).json()) as {
      onboarding: { state: string };
    };
    expect(mayaBoot.onboarding).toEqual({ state: 'done' });
    startMockSession(priya);
    const boot = (await (await request('bootstrap')).json()) as {
      onboarding: { state: string };
      user: { display_name: string };
    };
    expect(boot.user.display_name).toBe('Priya Rao');
    expect(boot.onboarding).toEqual({ state: 'pending' });
    expect(((await (await request('me')).json()) as { onboarding: unknown }).onboarding).toEqual({
      state: 'pending',
    });
  });
});

describe('mock onboarding: the admin policy routes (OS6e)', () => {
  it('lists every step with its owner, availability and policy', async () => {
    startMockSession(maya);
    const res = await request('admin/onboarding/steps');
    expect(res.status).toBe(200);
    const list = (await res.json()) as {
      items: { id: string; policy: string; owner: string; available: boolean }[];
    };
    expect(list.items.map((i) => [i.id, i.policy])).toEqual([
      ['google', 'required'],
      ['email', 'optional'],
      ['acme', 'required'],
      ['granola', 'optional'],
      ['github', 'optional'],
    ]);
    expect(list.items[0]).toMatchObject({ owner: 'core', available: true });
  });

  it('answers a member with 403', async () => {
    startMockSession(tom);
    expect((await request('admin/onboarding/steps')).status).toBe(403);
  });

  it('changes a policy with PATCH and the checklist follows', async () => {
    startMockSession(maya);
    const res = await request('admin/onboarding/steps/google', 'PATCH', { policy: 'off' });
    expect(res.status).toBe(200);
    expect(await res.json()).toMatchObject({ id: 'google', policy: 'off' });
    startMockSession(priya);
    expect((await onboarding()).steps.map((s) => s.id)).not.toContain('google');
  });

  it('refuses an unknown step, a bad policy and a stale sign-in', async () => {
    startMockSession(maya);
    const unknown = await request('admin/onboarding/steps/nope', 'PATCH', { policy: 'off' });
    expect(unknown.status).toBe(404);
    const bad = await request('admin/onboarding/steps/google', 'PATCH', { policy: 'x' });
    expect(bad.status).toBe(422);
    mockState.stepUpRequired = true;
    const stale = await request('admin/onboarding/steps/google', 'PATCH', { policy: 'off' });
    expect(stale.status).toBe(403);
    expect((await problemOf(stale)).code).toBe('step_up_required');
  });
});

describe('mock onboarding: the gate (ADR-0109 section 4)', () => {
  it('refuses a pending session outside the allow-list with 403 onboarding_required', async () => {
    startMockSession(priya);
    for (const path of ['me/tokens', 'me/preferences', 'admin/users', 'tasks']) {
      const res = await request(path);
      expect(res.status, path).toBe(403);
      expect((await problemOf(res)).code, path).toBe('onboarding_required');
    }
    const write = await request('me/tokens', 'POST', { name: 'cli' });
    expect(write.status).toBe(403);
    expect((await problemOf(write)).code).toBe('onboarding_required');
  });

  it('lets a pending session reach the allow-list', async () => {
    startMockSession(priya);
    for (const path of ['bootstrap', 'me', 'onboarding', 'integrations/catalog']) {
      expect((await request(path)).status, path).toBe(200);
    }
    expect((await request('integrations/connections')).status).toBe(200);
    expect((await connectGoogle()).status).toBe(202);
    const id = required((await onboarding()).steps[0]?.connection_id);
    expect((await post(`integrations/connections/${id}:disconnect`)).status).toBe(200);
    expect((await post(`integrations/connections/${id}:connect`, {})).status).toBe(202);
    expect((await post('onboarding/steps/granola:tick', {})).status).toBe(200);
  });

  it('does not gate a done person', async () => {
    expect((await request('me/tokens')).status).toBe(200);
    startMockSession(priya);
    expect((await request('me/tokens')).status).toBe(403);
  });
});
