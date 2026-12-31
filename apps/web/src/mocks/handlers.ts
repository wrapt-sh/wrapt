import type { ProblemDocument } from '@wrapt/api-client/query';
import type {
  AdminUser,
  AdminUserPatch,
  Bootstrap,
  CreatedPat,
  Me,
  Page,
  PatCreate,
  PatSummary,
  Preferences,
  PreferencesPatchBody,
  Role,
  SessionSummary,
} from '@wrapt/api-client/platform';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { userHandlers } from './users';
import { adminHandlers } from './admin-handlers';
import { adminGrantHandlers } from './admin-grants';
import { authSessionHandlers, holdsWizard, mockAuthScenario, mockLocalMode } from './auth';
import { accountAdminHandlers } from './account-admin';
import { passkeyHandlers } from './passkeys';
import { setupHandlers } from './setup';
import { mockMoveBlock, moveHandlers, moveRefusalHandlers } from './move';
import { moveInHandlers } from './move-in';
import { refHandlers } from './refs';
import { linkHandlers } from './links';
import { askHandlers, mockAskAvailability } from './asks';
import { inboxHandlers } from './inbox';
import { reviewHandlers } from './review';
import { commentHandlers } from './comments';
import { viewHandlers } from './views';
import { visitHandlers } from './visits';
import {
  authenticate,
  authenticateUnsafe,
  decodeCursor,
  encodeCursor,
  etag,
  expectedVersion,
  object,
  problem,
  versionConflict,
  type Authed,
} from './http';
import { coreHandlers } from './core';
import { campaignHandlers } from './campaigns';
import { campaignImportHandlers } from './campaigns-import';
import { campaignV1Handlers } from './campaigns-v1';
import { measureHandlers } from './campaigns-measure';
import { crmHandlers } from './crm';
import { crmPricingHandlers } from './crm-pricing';
import { pluginSetupHandlers } from './plugin-setup';
import { fileHandlers } from './files';
import { integrationsHandlers } from './integrations';
import { mockProjectsBootstrap, projectHandlers } from './projects';
import { limaRunnerHandlers } from './lima-runner';
import { pairingHandlers, runnerHandlers } from './runners';
import { runnerServerHandlers } from './runner-servers';
import { firstInviteHandlers } from './first-invite';
import { onboardingGate, onboardingHandlers, onboardingOf, withOnboarding } from './onboarding';
import { mailHandlers } from './mail';
import { mailDeliveryHandlers } from './mail-delivery';
import { marketplaceHandlers } from './marketplaces';
import { directoryHandlers } from './directory';
import { pluginHandlers } from './plugins';
import { pushHandlers } from './push';
import { loopHandlers } from './loops';
import { meetingHandlers } from './meetings';
import { boardHandlers } from './boards';
import { boardShortcutHandlers } from './boards-shortcuts';
import { boardVersionHandlers } from './boards-versions';
import { boardViewerHandlers } from './boards-viewers';
import { noteHandlers } from './notes';
import { taskHandlers, mockTasks } from './tasks';
import { threadHandlers } from './threads';
import { abHandlers } from './ab';
import { productHandlers } from './product-analytics';
import { revenueHandlers } from './revenue';
import { settingsHandlers } from './revenue-settings';
import { webHandlers } from './web-analytics';
import { searchHandlers } from './search';
import {
  MOCK_ENVIRONMENT,
  MOCK_FEATURES,
  MOCK_MIN_CLIENT_VERSION,
  MOCK_MODULES,
  MOCK_RELEASE,
  MOCK_USERS,
  initialSessions,
} from './fixtures';
import {
  currentMockSession,
  endMockSession,
  mockProfileOverride,
  mockState,
  saveMockProfileOverride,
} from './state';

/** Step-up (ADR-0009): a recent sign-in is needed for token and role changes; the toggle simulates the lack of one. */
const STEP_UP_PATHS = 'token and role changes';

const forbidden = () => problem(403, 'forbidden', 'This request was refused');
const stepUp = () =>
  problem(403, 'step_up_required', 'Confirm it is you', {
    detail: `Sign in again to change ${STEP_UP_PATHS}.`,
  });

function sessionsOf(auth: Authed): SessionSummary[] {
  if (mockState.sessions.length === 0) mockState.sessions = initialSessions(auth.session.sessionId);
  return mockState.sessions;
}

const noStore = { 'Cache-Control': 'no-store' };

/** Oldest first, `limit` (1 to 200, default 50) at a time after the person the cursor names. */
function usersPage(url: string): Page<AdminUser> | Response {
  const params = new URL(url).searchParams;
  const invalid = (name: string) =>
    problem(400, 'invalid_query', 'Invalid query parameter', {
      errors: [{ pointer: `/${name}`, code: 'invalid_parameter' }],
    });
  for (const name of params.keys())
    if (!['cursor', 'limit'].includes(name) || params.getAll(name).length > 1) return invalid(name);
  const limit = Number(params.get('limit') ?? 50);
  if (!Number.isInteger(limit) || limit < 1 || limit > 200) return invalid('limit');
  const cursor = params.get('cursor');
  const after = cursor === null ? undefined : decodeCursor(cursor);
  const start = after === undefined ? 0 : mockState.users.findIndex((u) => u.id === after) + 1;
  if (cursor !== null && start === 0) return invalid('cursor');
  const items = mockState.users.slice(start, start + limit);
  const more = start + limit < mockState.users.length;
  return {
    items: items.map(withOnboarding),
    next_cursor: more ? encodeCursor(items.at(-1)?.id) : null,
  };
}

/** The person as the server answers: the local owner's saved name and zone win (`PATCH /me`). */
function userOf(auth: Authed): Me['user'] {
  return auth.user.user.id === MOCK_USERS[0]?.user.id
    ? { ...auth.user.user, ...mockProfileOverride() }
    : auth.user.user;
}

/** Lower-case zone name to its canonical spelling, as the server matches. */
const ZONES = new Map<string, string>(
  [
    'UTC',
    ...((Intl as { supportedValuesOf?: (key: string) => string[] }).supportedValuesOf?.(
      'timeZone',
    ) ?? []),
  ].map((zone) => [zone.toLowerCase(), zone]),
);

function bootstrapFor(auth: Authed): Bootstrap {
  return {
    onboarding: { state: onboardingOf(auth.user.user.id).state },
    user: userOf(auth),
    role: auth.user.role,
    data_classes: auth.user.dataClasses,
    csrf_token: auth.session.csrfToken,
    settings: {},
    features: [...(mockTasks.enabled ? ['tasks.enabled'] : []), ...MOCK_FEATURES],
    release: { version: MOCK_RELEASE, min_client_version: MOCK_MIN_CLIENT_VERSION },
    environment: MOCK_ENVIRONMENT,
    telemetry: { dsn: null },
    // OV4f: `moving` while a move holds writes (the banner); the scenario is `wrapt.mock.move`.
    move: mockMoveBlock(),
    // Home's Ask (ADR-0129, plan E15): members and admins; off with `mockAsks.off`.
    ask: mockAskAvailability(auth.user.role),
    modules: MOCK_MODULES,
    preferences: mockState.preferences,
    // Projects (ADR-0112): from the projects mock, which holds the one Default project with
    // isolation off until a test or the visual spec seeds more.
    ...mockProjectsBootstrap(auth.user.user.id, auth.user.role),
    // Setup (ADR-0120): only the `wizard` scenarios hold an admin on it.
    ...(holdsWizard(mockAuthScenario()) &&
    auth.user.role === 'admin' &&
    mockState.setup.setupState === 'pending'
      ? { setup_pending: true }
      : {}),
  };
}

function currentRole(auth: Authed): Role {
  return mockState.users.find((u) => u.id === auth.user.user.id)?.role ?? auth.user.role;
}

let tokenCounter = 0;

/** The `/api/v1` handlers of the platform endpoints (the server document). */
const apiHandlers: HttpHandler[] = [
  http.get<never, never, Bootstrap | ProblemDocument>('/api/v1/bootstrap', () => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    return HttpResponse.json(bootstrapFor(auth), { headers: noStore });
  }),

  http.get<never, never, Me | ProblemDocument>('/api/v1/me', () => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    return HttpResponse.json(
      {
        user: userOf(auth),
        role: currentRole(auth),
        data_classes: auth.user.dataClasses,
        onboarding: { state: onboardingOf(auth.user.user.id).state },
      },
      { headers: noStore },
    );
  }),

  // Local profile edit: only the local owner, only while Wrapt has no account.
  http.patch<never, { display_name?: unknown; timezone?: unknown }, Me | ProblemDocument>(
    '/api/v1/me',
    async ({ request }) => {
      const auth = authenticateUnsafe(request);
      if (auth instanceof Response) return auth;
      if (!mockLocalMode() || auth.user.user.id !== MOCK_USERS[0]?.user.id) {
        return problem(409, 'conflict', 'This profile is managed elsewhere', {
          reason: 'profile_managed',
        });
      }
      const parsed: unknown = await request.json().catch(() => null);
      if (!object(parsed))
        return problem(400, 'malformed_request', 'The body is not a JSON object');
      const body = parsed as { display_name?: unknown; timezone?: unknown };
      if (Object.keys(parsed).some((key) => key !== 'display_name' && key !== 'timezone')) {
        return problem(400, 'unknown_field', 'Only display_name and timezone can change');
      }
      const errors: { pointer: string; code: string }[] = [];
      const changes: { display_name?: string; timezone?: string } = {};
      if (body.display_name !== undefined) {
        const name = typeof body.display_name === 'string' ? body.display_name.trim() : '';
        // eslint-disable-next-line no-control-regex -- the server refuses control characters
        if (name.length < 1 || name.length > 100 || /[\u0000-\u001f\u007f]/.test(name)) {
          errors.push({ pointer: '/display_name', code: 'invalid_name' });
        } else changes.display_name = name;
      }
      if (body.timezone !== undefined) {
        const zone =
          typeof body.timezone === 'string' ? ZONES.get(body.timezone.toLowerCase()) : undefined;
        if (zone === undefined) errors.push({ pointer: '/timezone', code: 'invalid_timezone' });
        else changes.timezone = zone;
      }
      if (errors.length > 0)
        return problem(422, 'validation_failed', 'Invalid profile', { errors });
      saveMockProfileOverride(changes);
      return HttpResponse.json(
        {
          user: userOf(auth),
          role: currentRole(auth),
          data_classes: auth.user.dataClasses,
          onboarding: { state: onboardingOf(auth.user.user.id).state },
        },
        { headers: noStore },
      );
    },
  ),

  http.get<never, never, { items: SessionSummary[] } | ProblemDocument>(
    '/api/v1/me/sessions',
    () => {
      const auth = authenticate();
      if (auth instanceof Response) return auth;
      return HttpResponse.json({ items: sessionsOf(auth) });
    },
  ),

  http.delete<{ id: string }, never, ProblemDocument | null>(
    '/api/v1/me/sessions/:id',
    ({ params, request }) => {
      const auth = authenticateUnsafe(request);
      if (auth instanceof Response) return auth;
      const sessions = sessionsOf(auth);
      const target = sessions.find((s) => s.id === params.id);
      if (!target) return problem(404, 'not_found', 'Session not found');
      mockState.sessions = sessions.filter((s) => s.id !== params.id);
      if (target.current) endMockSession();
      return new HttpResponse(null, { status: 204 });
    },
  ),

  http.get<never, never, { items: PatSummary[] } | ProblemDocument>('/api/v1/me/tokens', () => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    return HttpResponse.json({ items: mockState.tokens });
  }),

  http.post<never, PatCreate, CreatedPat | ProblemDocument>(
    '/api/v1/me/tokens',
    async ({ request }) => {
      const auth = authenticateUnsafe(request);
      if (auth instanceof Response) return auth;
      if (mockState.stepUpRequired) return stepUp();
      const body = await request.json().catch(() => null);
      const name = typeof body?.name === 'string' ? body.name.trim() : '';
      const days = body?.expires_in_days ?? 90;
      const errors: NonNullable<ProblemDocument['errors']> = [];
      if (name.length < 1 || name.length > 100) {
        errors.push({ pointer: '/name', code: 'length', message: 'Use 1 to 100 characters' });
      }
      if (!Number.isInteger(days) || days < 1 || days > 365) {
        errors.push({ pointer: '/expires_in_days', code: 'range', message: 'Use 1 to 365 days' });
      }
      if (errors.length > 0) return problem(422, 'validation_failed', 'Invalid token', { errors });
      tokenCounter += 1;
      const scopes = body?.scopes ?? ['tasks:write'];
      const created: CreatedPat = {
        id: `0192f3a0-0000-7000-8000-${String(tokenCounter).padStart(12, '0')}`,
        token: `hpat_mock_${tokenCounter.toString(16).padStart(4, '0')}_not-a-real-secret`,
        name,
        scopes,
        expires_at: new Date(Date.now() + days * 86_400_000).toISOString(),
      };
      mockState.tokens = [
        ...mockState.tokens,
        {
          id: created.id,
          name,
          scopes,
          created_at: new Date().toISOString(),
          expires_at: created.expires_at,
          last_used_at: null,
        },
      ];
      return HttpResponse.json(created, { status: 201, headers: noStore });
    },
  ),

  http.delete<{ id: string }, never, ProblemDocument | null>(
    '/api/v1/me/tokens/:id',
    ({ params, request }) => {
      const auth = authenticateUnsafe(request);
      if (auth instanceof Response) return auth;
      if (mockState.stepUpRequired) return stepUp();
      if (!mockState.tokens.some((t) => t.id === params.id)) {
        return problem(404, 'not_found', 'Token not found');
      }
      mockState.tokens = mockState.tokens.filter((t) => t.id !== params.id);
      return new HttpResponse(null, { status: 204 });
    },
  ),

  http.get('/api/v1/me/preferences', () => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    return HttpResponse.json(mockState.preferences, {
      headers: etag(mockState.preferences.version),
    });
  }),

  http.patch<never, PreferencesPatchBody, Preferences | ProblemDocument>(
    '/api/v1/me/preferences',
    async ({ request }) => {
      const auth = authenticateUnsafe(request);
      if (auth instanceof Response) return auth;
      const body = await request.json().catch(() => null);
      if (body === null || typeof body !== 'object') {
        return problem(422, 'validation_failed', 'Invalid preferences');
      }
      if (body.theme != null && !['system', 'light', 'dark'].includes(body.theme)) {
        return problem(422, 'validation_failed', 'Invalid preferences', {
          errors: [{ pointer: '/theme', code: 'enum' }],
        });
      }
      const expected = expectedVersion(request, body.expected_version);
      if (expected instanceof Response) return expected;
      if (expected !== undefined && expected !== mockState.preferences.version)
        return versionConflict(mockState.preferences);
      if (body.notifications != null && !object(body.notifications))
        return problem(422, 'validation_failed', 'Invalid notification choices');
      let notifications = structuredClone(mockState.preferences.notifications);
      // The mock server's registered Inbox types, including the Tasks module and review queue.
      const registeredTypes = [
        'comments.mention',
        'comments.reply',
        'metering.budget_threshold',
        'review.request',
        'review.apply_failed',
        'meetings.action',
        'loops.run_failed',
        'loops.auto_paused',
        'loops.permission_revoked',
        'tasks.assigned',
        'tasks.suggested',
        'tasks.overdue',
        'threads.waiting_for_reply',
        'threads.approval_requested',
        'threads.failed',
        'threads.handover_requested',
        'threads.ttl_warning',
        'threads.bucket_unhealthy',
        'threads.containment',
      ];
      for (const [key, channels] of Object.entries(body.notifications ?? {})) {
        const known = key.includes('.')
          ? registeredTypes.includes(key)
          : [
              'assignment',
              'mention',
              'review_request',
              'action_item',
              'decision_due',
              'alert',
            ].includes(key);
        if (!known)
          return problem(422, 'validation_failed', 'Unknown inbox class or type', {
            errors: [
              {
                pointer: `/notifications/${key}`,
                code: 'unknown',
                message: 'Expected an inbox class or a registered type id.',
              },
            ],
          });
        if (!object(channels))
          return problem(422, 'validation_failed', 'Invalid notification choices');
        let nextChannels = { ...notifications[key] };
        for (const [channel, enabled] of Object.entries(channels)) {
          if (enabled !== null && typeof enabled !== 'boolean')
            return problem(
              422,
              'validation_failed',
              'A notification choice must be true, false or null',
            );
          if (channel === 'in_app') {
            if (enabled === false)
              return problem(422, 'validation_failed', 'In-app notifications cannot be turned off');
            continue;
          }
          if (!['email_immediate', 'email_digest', 'push', 'slack'].includes(channel))
            return problem(422, 'validation_failed', 'Unknown notification channel');
          if (enabled === null)
            nextChannels = Object.fromEntries(
              Object.entries(nextChannels).filter(([name]) => name !== channel),
            );
          else nextChannels[channel] = enabled;
        }
        if (Object.keys(nextChannels).length > 0) notifications[key] = nextChannels;
        else
          notifications = Object.fromEntries(
            Object.entries(notifications).filter(([name]) => name !== key),
          );
      }
      const changes: Record<string, unknown> = { ...body };
      delete changes.expected_version;
      delete changes.notifications;
      const next: Record<string, unknown> = { ...mockState.preferences };
      for (const [key, value] of Object.entries(changes)) {
        if (value !== undefined && value !== null) next[key] = value;
      }
      if ('time_zone' in body) next.time_zone = body.time_zone;
      if ('quiet_hours' in body) next.quiet_hours = body.quiet_hours;
      next.notifications = notifications;
      next.version =
        mockState.preferences.version +
        (Object.keys(body).some((k) => k !== 'expected_version') ? 1 : 0);
      mockState.preferences = next as unknown as Preferences;
      return HttpResponse.json(mockState.preferences, {
        headers: etag(mockState.preferences.version),
      });
    },
  ),

  http.get<never, never, Page<AdminUser> | ProblemDocument>(
    '/api/v1/admin/users',
    ({ request }) => {
      const auth = authenticate();
      if (auth instanceof Response) return auth;
      if (currentRole(auth) !== 'admin') return forbidden();
      const page = usersPage(request.url);
      return page instanceof Response ? page : HttpResponse.json(page);
    },
  ),

  http.patch<{ id: string }, AdminUserPatch, AdminUser | ProblemDocument>(
    '/api/v1/admin/users/:id',
    async ({ params, request }) => {
      const auth = authenticateUnsafe(request);
      if (auth instanceof Response) return auth;
      if (currentRole(auth) !== 'admin') return forbidden();
      if (mockState.stepUpRequired) return stepUp();
      const target = mockState.users.find((u) => u.id === params.id);
      if (!target) return problem(404, 'not_found', 'User not found');
      const body = await request.json().catch(() => null);
      const role = body?.role ?? undefined;
      if (role !== undefined && !['admin', 'member', 'guest'].includes(role)) {
        return problem(422, 'validation_failed', 'Invalid role', {
          errors: [{ pointer: '/role', code: 'enum' }],
        });
      }
      if (role !== undefined && target.role === 'admin' && role !== 'admin') {
        const admins = mockState.users.filter((u) => u.role === 'admin' && u.status === 'active');
        if (admins.length <= 1) {
          return problem(409, 'conflict', 'This is the last admin', {
            detail: 'Make someone else an admin first.',
          });
        }
      }
      const updated: AdminUser = { ...target, ...(role === undefined ? {} : { role }) };
      mockState.users = mockState.users.map((u) => (u.id === target.id ? updated : u));
      return HttpResponse.json(withOnboarding(updated));
    },
  ),
];

/** `/auth/*` navigations that the browser cannot send to MSW; reached by the SPA's `fetch` in mock mode (D22). */
const authHandlers: HttpHandler[] = [
  http.post('/auth/logout', ({ request }) => {
    const session = currentMockSession();
    // As the server: a wrong token is refused; no session at all has nothing to protect.
    if (session && request.headers.get('X-CSRF-Token') !== session.csrfToken) return forbidden();
    endMockSession();
    return new HttpResponse(null, { status: 204 });
  }),
];

const allHandlers: HttpHandler[] = [
  // First: a pending person is refused outside the allow-list before any other handler runs.
  onboardingGate,
  // OV4f: a moved or receiving Wrapt answers the bootstrap and the sign-in options itself.
  ...moveRefusalHandlers,
  ...apiHandlers,
  ...setupHandlers,
  ...moveHandlers,
  ...moveInHandlers,
  ...accountAdminHandlers,
  ...authSessionHandlers,
  ...passkeyHandlers,
  ...onboardingHandlers,
  ...firstInviteHandlers,
  ...projectHandlers,
  ...pluginHandlers,
  ...directoryHandlers,
  ...marketplaceHandlers,
  ...inboxHandlers,
  ...askHandlers,
  ...reviewHandlers,
  ...commentHandlers,
  ...viewHandlers,
  ...visitHandlers,
  ...noteHandlers,
  ...boardShortcutHandlers,
  ...boardHandlers,
  ...boardVersionHandlers,
  ...boardViewerHandlers,
  // Cloud runner servers first: their unpair guard falls through to the runners mock.
  ...runnerServerHandlers,
  // Before `runnerHandlers`: it adds the managed-lima profile to the runner list while it exists.
  ...limaRunnerHandlers,
  // Before `threadHandlers`: `GET /threads/runners` (OV4e) would read as a thread key.
  ...runnerHandlers,
  ...pairingHandlers,
  ...threadHandlers,
  ...integrationsHandlers,
  ...mailHandlers,
  ...mailDeliveryHandlers,
  ...pushHandlers,
  ...loopHandlers,
  ...meetingHandlers,
  ...crmHandlers,
  ...crmPricingHandlers,
  ...pluginSetupHandlers,
  // Before `campaignHandlers`: `/campaigns/currency`, `/campaigns/import/...` and the like would read
  // as a campaign key.
  ...campaignImportHandlers,
  ...campaignV1Handlers,
  ...measureHandlers,
  ...campaignHandlers,
  ...webHandlers,
  ...productHandlers,
  ...abHandlers,
  ...revenueHandlers,
  ...settingsHandlers,
  ...taskHandlers,
  ...fileHandlers,
  ...refHandlers,
  ...linkHandlers,
  ...searchHandlers,
  ...authHandlers,
  ...userHandlers,
  ...adminGrantHandlers,
  ...adminHandlers,
];

export const handlers: HttpHandler[] = __WRAPT_CORE__ ? coreHandlers(allHandlers) : allHandlers;

/** Handler paths in OpenAPI form (`/x/{id}`), for the path check. */
export function handlerPaths(list: readonly HttpHandler[] = handlers): string[] {
  // Presigned object-store URLs are outside the app's OpenAPI document. Command colons are
  // escaped for MSW and stay literal; other `:name` segments become `{name}`.
  return list
    .map((h) => String(h.info.path))
    .filter((path) => path.startsWith('/') && !path.includes('*'))
    .map((path) =>
      path
        .replace(/\\:/g, '\u0000')
        .replace(/:(\w+)/g, '{$1}')
        .replaceAll('\u0000', ':'),
    );
}
