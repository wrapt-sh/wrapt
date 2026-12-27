import type {
  AdminUser,
  CreateInviteResponse,
  CreateInviteResult,
  InvitePreview,
  InviteRetry,
  InviteState,
  InviteView,
  OnboardingStep,
  OnboardingView,
  Role,
} from '@wrapt/api-client/platform';
import { http, HttpResponse, type HttpHandler } from 'msw';
import {
  authenticate,
  authenticateUnsafe,
  decodeCursor,
  encodeCursor,
  jsonBody,
  object,
  problem,
  roleOf,
  type Authed,
} from './http';
import { GMAIL_SEND_SCOPE } from '@wrapt/api-client/platform';
import { currentMockConnections, mockCatalog } from './integrations';
import {
  INVITE_TTL_MS,
  MOCK_INVITE_ORIGIN,
  MOCK_WORKSPACE_DOMAIN,
  previewFixtures,
  type MockInvite,
  type MockOnboardingPerson,
  type MockStepPolicy,
} from './onboarding-fixtures';
import { mockLocalMode } from './auth';
import { firstInvitePending, markFirstInviteMade, mockChecklist } from './first-invite';
import { currentMockSession, mockState } from './state';

/**
 * The mock of ADR-0109: invites, the sign-in endpoints, the first-run checklist and the gate that
 * answers `403 onboarding_required` to a pending person. The shapes are OB1's contract (plan
 * section 3). The checklist is derived from the mock integrations connections.
 */

const noStore = { 'Cache-Control': 'no-store' };
const EMAIL = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;
const ROLES: readonly Role[] = ['admin', 'member', 'guest'];
const INVITE_STATES: readonly InviteState[] = ['pending', 'expired', 'redeemed', 'revoked'];

/** Tests and mocks: the instance policy of one onboarding step (OS6e). */
export function setMockStepPolicy(id: string, policy: MockStepPolicy): void {
  mockState.onboarding.policies[id] = policy;
}
/** Tests: whether the mock server can send email (`email_enabled` of the create answer). */
export function setMockEmailEnabled(enabled: boolean): void {
  mockState.onboarding.emailEnabled = enabled;
}
/** Tests and mocks: whether the checklist lists the optional `email` step after Google (OB4). */
export function setMockEmailStep(listed: boolean): void {
  mockState.onboarding.emailStep = listed;
}
/** Tests and mocks: the invite the retry cookie would hold (`null`: no cookie). */
export function setMockInviteRetry(retry: InviteRetry | null): void {
  mockState.onboarding.retry = retry;
}

const DEFAULT_PERSON: MockOnboardingPerson = {
  state: 'done',
  onboardedAt: null,
  needsAttention: false,
  invitedBy: null,
  granola: false,
};
/** A person without an entry is `done`. */
export function onboardingOf(userId: string): MockOnboardingPerson {
  return mockState.onboarding.people[userId] ?? DEFAULT_PERSON;
}
function update(userId: string, change: Partial<MockOnboardingPerson>): MockOnboardingPerson {
  const next = { ...onboardingOf(userId), ...change };
  mockState.onboarding.people[userId] = next;
  return next;
}

/** An `AdminUser` row with the members OB1 adds. */
export function withOnboarding(user: AdminUser): AdminUser {
  const person = onboardingOf(user.id);
  return {
    ...user,
    invited_by: person.invitedBy,
    onboarding: {
      state: person.state,
      onboarded_at: person.onboardedAt,
      steps_done:
        person.state === 'pending'
          ? stepsFor(user.id).filter((s) => s.required && s.status === 'connected').length
          : null,
      steps_total:
        person.state === 'pending' ? stepsFor(user.id).filter((s) => s.required).length : null,
      needs_attention: person.state === 'done' && person.needsAttention,
    },
  };
}

// ---------------------------------------------------------------- the checklist

/** A step before the instance policy and the registry's own fields are applied. */
type RawStep = Omit<
  OnboardingStep,
  | 'owner'
  | 'policy'
  | 'kind'
  | 'provider'
  | 'description'
  | 'provider_name'
  | 'action_label'
  | 'hint'
  | 'waits_for'
  | 'icon'
>;

/** What the registry says about each step (OS6e): owner, kind, connector and one line of copy. */
const STEP_META: Readonly<
  Record<
    string,
    Pick<
      OnboardingStep,
      | 'owner'
      | 'kind'
      | 'provider'
      | 'description'
      | 'title'
      | 'provider_name'
      | 'action_label'
      | 'hint'
      | 'waits_for'
      | 'icon'
    > & {
      /** The catalog connector whose configuration makes the step available. */
      connector: string | null;
    }
  >
> = {
  google: {
    title: 'Connect Google',
    owner: 'core',
    kind: 'connection',
    provider: 'google',
    description: 'Calendar and Meet recordings.',
    connector: 'google',
  },
  email: {
    title: 'Send email from your Gmail',
    owner: 'core',
    kind: 'connection',
    provider: 'google',
    description: 'Write to customers from your own address.',
    connector: 'google',
  },
  acme: {
    title: 'Add your personal Acme key',
    owner: 'core',
    kind: 'connection',
    provider: 'acme',
    description: 'Your agent threads use this key to read and write Acme as you.',
    provider_name: 'Acme',
    action_label: 'Add your Acme key',
    hint: 'You enter the base URL and a token. The token is write-only: Wrapt never shows it back.',
    waits_for: 'google',
    icon: 'key',
    connector: 'acme',
  },
  granola: {
    title: 'Share your Granola notes with Wrapt',
    owner: 'meetings',
    kind: 'self_report',
    provider: null,
    description: 'Add your meeting notes to the Wrapt folder.',
    connector: null,
  },
  github: {
    title: 'Connect your GitHub account',
    owner: 'core',
    kind: 'connection',
    provider: 'github_user',
    description: 'Show your name on your pull requests.',
    connector: 'github_user',
  },
};
const STEP_ORDER = ['google', 'email', 'acme', 'granola', 'github'] as const;

/** A step with no entry is optional. */
const policyOf = (id: string): MockStepPolicy => mockState.onboarding.policies[id] ?? 'optional';

function providerStep(userId: string, id: 'google' | 'acme', title: string): RawStep {
  const base = { id, title, account: null, connection_id: null, reason: null };
  const entry = mockCatalog().find((c) => c.id === id);
  // A provider that is not configured here is not required (SHL-FR-126).
  if (!entry?.configured) return { ...base, required: false, status: 'unavailable' };
  const mine = currentMockConnections().filter(
    (c) => c.provider === id && c.scope_kind === 'user' && c.owner?.id === userId,
  );
  const live = mine.filter((c) => c.status !== 'revoked');
  const connection = live.find((c) => c.status === 'active') ?? live[0];
  if (!connection) return { ...base, required: true, status: 'todo' };
  const detail = { connection_id: connection.id, account: null as string | null };
  if (connection.status !== 'active')
    return { ...base, ...detail, required: true, status: 'needs_reconnect' };
  if (id === 'google' && !connection.granted_scopes.some((s) => s.includes('calendar')))
    return {
      ...base,
      ...detail,
      required: true,
      status: 'needs_reconnect',
      reason: 'scope_missing',
    };
  return {
    ...base,
    ...detail,
    account: id === 'google' ? connection.external_account_id : connection.display_name,
    required: true,
    status: 'connected',
  };
}

/** The optional GitHub step (OB3): left out when the server has no GitHub OAuth app. */
function githubStep(userId: string): RawStep[] {
  const base = {
    id: 'github',
    title: 'Connect your GitHub account',
    required: false,
    account: null,
    connection_id: null,
    reason: null,
  };
  if (!mockCatalog().find((c) => c.id === 'github_user')?.configured) return [];
  const mine = currentMockConnections().filter(
    (c) => c.provider === 'github_user' && c.scope_kind === 'user' && c.owner?.id === userId,
  );
  const live = mine.filter((c) => c.status !== 'revoked');
  const connection = live.find((c) => c.status === 'active') ?? live[0];
  if (!connection) return [{ ...base, status: 'todo' }];
  const detail = { connection_id: connection.id };
  if (connection.status !== 'active') return [{ ...base, ...detail, status: 'needs_reconnect' }];
  return [{ ...base, ...detail, account: connection.display_name, status: 'connected' }];
}

/**
 * The optional email step (OB4, ADR-0110): connected when the person's Google connection holds
 * `gmail.send`; it never gates `can_complete`. Listed by default (OB4); `setMockEmailStep(false)` hides it, as a server without Gmail would.
 */
function emailStep(userId: string): RawStep[] {
  if (!mockState.onboarding.emailStep) return [];
  const base = {
    id: 'email',
    title: 'Send email from your Gmail',
    required: false,
    account: null,
    connection_id: null,
    reason: null,
  };
  if (!mockCatalog().find((c) => c.id === 'google')?.configured)
    return [{ ...base, status: 'unavailable' }];
  const google = currentMockConnections().find(
    (c) =>
      c.provider === 'google' &&
      c.scope_kind === 'user' &&
      c.owner?.id === userId &&
      c.status !== 'revoked',
  );
  if (!google) return [{ ...base, status: 'todo' }];
  const detail = { connection_id: google.id };
  if (google.status !== 'active') return [{ ...base, ...detail, status: 'needs_reconnect' }];
  return google.granted_scopes.includes(GMAIL_SEND_SCOPE)
    ? [{ ...base, ...detail, account: google.external_account_id, status: 'connected' }]
    : [{ ...base, ...detail, status: 'todo' }];
}

/** Done for the person: connected, or ticked. */
const satisfied = (step: Pick<OnboardingStep, 'status'>) =>
  step.status === 'connected' || step.status === 'done';

/**
 * The checklist as the server lists it: the registry's fields and the instance policy applied; an
 * `off` step is not listed, an optional or unavailable step is not required.
 */
function stepsFor(userId: string): OnboardingStep[] {
  const raw: RawStep[] = [
    providerStep(userId, 'google', 'Connect Google'),
    ...emailStep(userId),
    providerStep(userId, 'acme', 'Add your personal Acme key'),
    {
      id: 'granola',
      title: 'Share your Granola notes with Wrapt',
      required: false,
      status: onboardingOf(userId).granola ? 'done' : 'todo',
      account: null,
      connection_id: null,
      reason: null,
    },
    ...githubStep(userId),
  ];
  return raw.flatMap((step) => {
    const policy = policyOf(step.id);
    const meta = STEP_META[step.id];
    if (policy === 'off' || meta === undefined) return [];
    return [
      {
        ...step,
        owner: meta.owner,
        kind: meta.kind,
        provider: meta.provider ?? null,
        description: meta.description ?? null,
        ...(meta.provider_name ? { provider_name: meta.provider_name } : {}),
        ...(meta.action_label ? { action_label: meta.action_label } : {}),
        ...(meta.hint ? { hint: meta.hint } : {}),
        ...(meta.waits_for ? { waits_for: meta.waits_for } : {}),
        ...(meta.icon ? { icon: meta.icon } : {}),
        policy,
        required: policy === 'required' && step.status !== 'unavailable',
      },
    ];
  });
}

function viewFor(userId: string): OnboardingView {
  const person = onboardingOf(userId);
  const steps = stepsFor(userId);
  return {
    state: person.state,
    required: person.state === 'pending',
    can_complete: steps.filter((s) => s.required).every(satisfied),
    steps,
  };
}

// ---------------------------------------------------------------- admin policy (OS6e)

/** One row of `GET /api/v1/admin/onboarding/steps`, the shape of the generated admin view. */
function adminStep(id: (typeof STEP_ORDER)[number]) {
  const meta = STEP_META[id];
  const connector = meta?.connector ?? null;
  const available =
    connector === null || mockCatalog().find((c) => c.id === connector)?.configured === true;
  return {
    id,
    title: meta?.title ?? id,
    description: meta?.description ?? '',
    owner: meta?.owner ?? 'core',
    available,
    policy: policyOf(id),
    default_policy: 'optional' as const,
    kind: meta?.kind ?? 'connection',
    provider: meta?.provider ?? null,
  };
}
const POLICIES: readonly string[] = ['required', 'optional', 'off'];

// ---------------------------------------------------------------- invites

const inviteState = (i: MockInvite): InviteState =>
  i.state === 'pending' && Date.parse(i.expires_at) <= Date.now() ? 'expired' : i.state;
const open = (i: MockInvite) => ['pending', 'expired'].includes(inviteState(i));
function view(invite: MockInvite): InviteView {
  const copy: Partial<MockInvite> = { ...invite };
  delete copy.token;
  return { ...(copy as InviteView), state: inviteState(invite) };
}
function random(): string {
  return Array.from(crypto.getRandomValues(new Uint8Array(24)), (b) =>
    b.toString(16).padStart(2, '0'),
  ).join('');
}
const forbidden = () => problem(403, 'forbidden', 'This request was refused');
const notFound = () => problem(404, 'not_found', 'Not found');
const stepUp = () =>
  problem(403, 'step_up_required', 'Confirm it is you', {
    detail: 'Sign in again to invite an admin.',
  });
/** A problem with extension members (`missing`, `state`), which `problem()` does not type. */
function problemWith(status: number, code: string, title: string, extension: object) {
  return HttpResponse.json(
    { type: `https://wrapt.example/problems/${code}`, title, status, code, ...extension },
    { status, headers: { 'Content-Type': 'application/problem+json' } },
  );
}

function admin(request: Request): Authed | Response {
  const auth = authenticateUnsafe(request);
  if (auth instanceof Response) return auth;
  return roleOf(auth) === 'admin' ? auth : forbidden();
}

function mint(
  auth: Authed,
  email: string,
  role: Role,
  sendEmail: boolean,
): { invite: MockInvite; link: string; emailStatus: 'sent' | 'not_requested' } {
  const state = mockState.onboarding;
  state.seq += 1;
  const now = Date.now();
  const token = `hrn_inv_${random()}`;
  const invite: MockInvite = {
    id: `0192f3a0-0000-7000-8000-${(0xe100 + state.seq).toString(16).padStart(12, '0')}`,
    token,
    email,
    role,
    state: 'pending',
    revoke_reason: null,
    created_at: new Date(now).toISOString(),
    expires_at: new Date(now + INVITE_TTL_MS).toISOString(),
    redeemed_at: null,
    revoked_at: null,
    invited_by: { id: auth.user.user.id, name: auth.user.user.display_name },
    redeemed_user: null,
    delivery: sendEmail ? 'email' : 'link',
  };
  state.invites.push(invite);
  return {
    invite,
    link: `${MOCK_INVITE_ORIGIN}/invite#${token}`,
    emailStatus: sendEmail && state.emailEnabled ? 'sent' : 'not_requested',
  };
}

function close(invite: MockInvite, reason: 'revoked' | 'resent' | 'expired'): void {
  invite.state = 'revoked';
  invite.revoke_reason = reason;
  invite.revoked_at = new Date().toISOString();
}

function createOne(auth: Authed, raw: unknown, role: Role, sendEmail: boolean): CreateInviteResult {
  const email = typeof raw === 'string' ? raw.trim().toLowerCase() : '';
  if (!EMAIL.test(email)) return { email, outcome: 'invalid_email' };
  if (role !== 'guest' && email.split('@')[1] !== MOCK_WORKSPACE_DOMAIN)
    return { email, outcome: 'invalid_domain' };
  if (mockState.users.some((u) => u.email.toLowerCase() === email))
    return { email, outcome: 'already_a_user' };
  const existing = mockState.onboarding.invites.find((i) => i.email === email && open(i));
  if (existing && inviteState(existing) === 'pending') return { email, outcome: 'invite_pending' };
  // An open but expired invite is closed and replaced (ADR-0109 section 2).
  if (existing) close(existing, 'expired');
  const made = mint(auth, email, role, sendEmail);
  return {
    email,
    outcome: 'invited',
    invite: view(made.invite),
    link: made.link,
    email_status: made.emailStatus,
  };
}

const onboardingHandlers: HttpHandler[] = [
  http.post('/api/v1/admin/invites', async ({ request }) => {
    const auth = admin(request);
    if (auth instanceof Response) return auth;
    // OV1b plan D8: while Wrapt has no account, nobody can be invited.
    if (mockLocalMode()) return problem(409, 'account_required', 'Create your account first');
    // OV5d: the first invite waits for the checklist (ADR-0125 section 7).
    if (firstInvitePending()) {
      const checklist = mockChecklist();
      if (!checklist.ready)
        return problemWith(
          409,
          'first_invite_checklist_incomplete',
          'Finish the first-invite checklist first',
          { items: checklist.items.filter((i) => i.required && i.state !== 'green') },
        );
    }
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const emails = body['emails'];
    const role = body['role'] as Role;
    if (!Array.isArray(emails) || emails.length < 1 || emails.length > 50)
      return problem(422, 'validation_failed', 'Invite 1 to 50 addresses at a time', {
        errors: [{ pointer: '/emails', code: 'length', message: 'Use 1 to 50 addresses' }],
      });
    if (!ROLES.includes(role))
      return problem(422, 'validation_failed', 'Invalid role', {
        errors: [{ pointer: '/role', code: 'enum' }],
      });
    if (role === 'admin' && mockState.stepUpRequired) return stepUp();
    const sendEmail = body['send_email'] !== false;
    const answer: CreateInviteResponse = {
      email_enabled: mockState.onboarding.emailEnabled,
      results: emails.map((raw) => createOne(auth, raw, role, sendEmail)),
    };
    if (answer.results.some((r) => r.outcome === 'invited')) markFirstInviteMade();
    return HttpResponse.json(answer, { headers: noStore });
  }),

  http.get('/api/v1/admin/invites', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    if (roleOf(auth) !== 'admin') return forbidden();
    const params = new URL(request.url).searchParams;
    const state = params.get('state');
    if (state !== null && !INVITE_STATES.includes(state as InviteState))
      return problem(422, 'invalid_query', 'Invalid query parameter state');
    const rawLimit = params.get('limit');
    const limit = rawLimit === null ? 50 : Number(rawLimit);
    if (!Number.isInteger(limit) || limit < 1 || limit > 100)
      return problem(422, 'invalid_query', 'limit must be from 1 to 100');
    const cursor = params.get('cursor');
    const decoded = cursor === null ? 0 : decodeCursor(cursor);
    if (typeof decoded !== 'number') return problem(422, 'invalid_query', 'Invalid cursor');
    const rows = mockState.onboarding.invites
      .map((invite, index) => ({ invite, index }))
      .filter(({ invite }) => state === null || inviteState(invite) === state)
      .sort(
        (a, b) =>
          Date.parse(b.invite.created_at) - Date.parse(a.invite.created_at) || b.index - a.index,
      )
      .map(({ invite }) => view(invite));
    const items = rows.slice(decoded, decoded + limit);
    return HttpResponse.json(
      {
        items,
        next_cursor: decoded + limit < rows.length ? encodeCursor(decoded + limit) : null,
        email_enabled: mockState.onboarding.emailEnabled,
      },
      { headers: noStore },
    );
  }),

  http.post('/api/v1/admin/invites/:id\\:resend', async ({ params, request }) => {
    const auth = admin(request);
    if (auth instanceof Response) return auth;
    const old = mockState.onboarding.invites.find((i) => i.id === params['id']);
    if (!old) return notFound();
    if (!open(old))
      return problem(409, 'conflict', 'Only a pending or expired invite can be resent');
    if (old.role === 'admin' && mockState.stepUpRequired) return stepUp();
    const body: unknown = await request.json().catch(() => null);
    const sendEmail = !(object(body) && body['send_email'] === false);
    close(old, 'resent');
    const made = mint(auth, old.email, old.role, sendEmail);
    return HttpResponse.json(
      { invite: view(made.invite), link: made.link, email_status: made.emailStatus },
      { headers: noStore },
    );
  }),

  http.post('/api/v1/admin/invites/:id\\:revoke', ({ params, request }) => {
    const auth = admin(request);
    if (auth instanceof Response) return auth;
    const invite = mockState.onboarding.invites.find((i) => i.id === params['id']);
    if (!invite) return notFound();
    if (!open(invite)) return problem(409, 'conflict', 'This invite is already closed');
    close(invite, 'revoked');
    return HttpResponse.json(view(invite), { headers: noStore });
  }),

  http.get('/api/v1/admin/onboarding/steps', () => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    if (roleOf(auth) !== 'admin') return forbidden();
    return HttpResponse.json({ items: STEP_ORDER.map(adminStep) }, { headers: noStore });
  }),

  http.patch('/api/v1/admin/onboarding/steps/:id', async ({ params, request }) => {
    const auth = admin(request);
    if (auth instanceof Response) return auth;
    const id = STEP_ORDER.find((step) => step === params['id']);
    if (id === undefined) return notFound();
    if (mockState.stepUpRequired)
      return problem(403, 'step_up_required', 'Confirm it is you', {
        detail: 'Sign in again to change a requirement.',
      });
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const policy = body['policy'];
    if (typeof policy !== 'string' || !POLICIES.includes(policy))
      return problem(422, 'validation_failed', 'Invalid policy', {
        errors: [{ pointer: '/policy', code: 'enum' }],
      });
    setMockStepPolicy(id, policy as MockStepPolicy);
    return HttpResponse.json(adminStep(id), { headers: noStore });
  }),

  http.get('/api/v1/onboarding', () => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    return HttpResponse.json(viewFor(auth.user.user.id), { headers: noStore });
  }),

  http.post('/api/v1/onboarding\\:complete', ({ request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    const userId = auth.user.user.id;
    if (onboardingOf(userId).state === 'pending') {
      const missing = stepsFor(userId)
        .filter((s) => s.required && !satisfied(s))
        .map((s) => s.id);
      if (missing.length > 0)
        return problemWith(409, 'onboarding_incomplete', 'Finish the required steps', { missing });
      update(userId, { state: 'done', onboardedAt: new Date().toISOString() });
    }
    return HttpResponse.json(viewFor(userId), { headers: noStore });
  }),

  http.post('/api/v1/onboarding/steps/:id\\:tick', async ({ params, request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    if (params['id'] !== 'granola')
      return problem(422, 'validation_failed', 'Only the Granola step can be ticked');
    const body: unknown = await request.json().catch(() => null);
    const done = !(object(body) && body['done'] === false);
    update(auth.user.user.id, { granola: done });
    return HttpResponse.json(viewFor(auth.user.user.id), { headers: noStore });
  }),

  // The unauthenticated sign-in endpoints (`/auth/invite/*`).
  http.post('/auth/invite/preview', async ({ request }) => {
    const found = await lookupToken(request);
    return found ? HttpResponse.json(found, { headers: noStore }) : notFound();
  }),

  http.post('/auth/invite/start', async ({ request }) => {
    const body: unknown = await request.json().catch(() => null);
    const token = object(body) ? body['token'] : undefined;
    let who: { state: InviteState; email: string } | undefined;
    let retry = false;
    if (typeof token === 'string') {
      who = await lookupToken(token);
    } else {
      // The retry: the invite comes from the cookie.
      who = mockState.onboarding.retry ?? undefined;
      retry = true;
    }
    if (!who) return notFound();
    if (who.state !== 'pending')
      return problemWith(409, 'conflict', 'This invite cannot be used', { state: who.state });
    const url = `/auth/login?return=${encodeURIComponent('/welcome')}&invite_email=${encodeURIComponent(who.email)}${retry ? '&prompt=select_account' : ''}`;
    return HttpResponse.json({ authorization_url: url }, { headers: noStore });
  }),

  http.get('/auth/invite/retry', () => {
    const retry = mockState.onboarding.retry;
    return retry ? HttpResponse.json(retry, { headers: noStore }) : notFound();
  }),
];

async function lookupToken(input: Request | string): Promise<InvitePreview | undefined> {
  let token: unknown = input;
  if (typeof input !== 'string') {
    const body: unknown = await input.json().catch(() => null);
    token = object(body) ? body['token'] : undefined;
  }
  if (typeof token !== 'string' || !token.startsWith('hrn_inv_')) return undefined;
  const invite = mockState.onboarding.invites.find((i) => i.token === token);
  if (invite)
    return {
      state: inviteState(invite),
      email: invite.email,
      role: invite.role,
      invited_by_name: invite.invited_by.name,
      expires_at: invite.expires_at,
    };
  return previewFixtures()[token];
}

// ---------------------------------------------------------------- the gate (ADR-0109 section 4)

const ALLOWED: readonly [method: string, pattern: RegExp][] = [
  ['GET', /^\/api\/v1\/bootstrap$/],
  ['GET', /^\/api\/v1\/me$/],
  ['GET', /^\/api\/v1\/onboarding$/],
  ['POST', /^\/api\/v1\/onboarding:complete$/],
  ['POST', /^\/api\/v1\/onboarding\/steps\/[^/]+:tick$/],
  ['GET', /^\/api\/v1\/integrations\/catalog$/],
  ['GET', /^\/api\/v1\/integrations\/connections$/],
  ['POST', /^\/api\/v1\/integrations\/connections:connect$/],
  ['POST', /^\/api\/v1\/integrations\/connections\/[^/]+:connect$/],
  ['POST', /^\/api\/v1\/integrations\/connections\/[^/]+:disconnect$/],
  ['GET', /^\/api\/v1\/integrations\/oauth\/callback$/],
];

/**
 * First in `handlers`: a pending session gets `403 onboarding_required` for every `/api/v1` call
 * outside the allow-list; anything else falls through to the other handlers.
 */
export const onboardingGate: HttpHandler = http.all('/api/v1/*', ({ request }) => {
  const session = currentMockSession();
  if (!session || onboardingOf(session.userId).state !== 'pending') return undefined;
  const path = new URL(request.url).pathname;
  if (ALLOWED.some(([method, pattern]) => method === request.method && pattern.test(path)))
    return undefined;
  return problem(403, 'onboarding_required', 'Finish setting up Wrapt first', {
    detail: 'Complete the onboarding checklist to continue.',
  });
});

export { onboardingHandlers };
