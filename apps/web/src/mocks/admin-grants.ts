import type { AdminGrant, DataClass } from '@wrapt/api-client/platform';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { authenticate, authenticateUnsafe, jsonBody, problem, roleOf } from './http';
import { ensureMockSingleUserGrants, mockState } from './state';

/** The built-in classes the API accepts (`DataClass::ALL`). */
const CLASSES: readonly DataClass[] = [
  'revenue',
  'crm.pii',
  'recordings.private',
  'analytics.pii',
  'secrets',
];

const refused = () => problem(403, 'forbidden', 'This request was refused');
const stepUp = () =>
  problem(403, 'step_up_required', 'Confirm it is you', {
    detail: 'Sign in again to change data class grants.',
  });
const invalid = (pointer: string, title: string) =>
  problem(422, 'validation_failed', title, { errors: [{ pointer, code: 'invalid' }] });

const active = (g: AdminGrant): boolean =>
  g.revoked_at === null && (g.expires_at === null || Date.parse(g.expires_at) > Date.now());

/**
 * `GET`, `POST` and `PATCH /api/v1/admin/grants` (admin-grants D2, D5). `mockState.grants` is the
 * one source of every mock person's data classes, so a grant or a revoke changes the next
 * bootstrap and every route that checks a class.
 */
export const adminGrantHandlers: HttpHandler[] = [
  http.get('/api/v1/admin/grants', () => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    if (roleOf(auth) !== 'admin') return refused();
    ensureMockSingleUserGrants();
    const items = mockState.grants
      .filter(active)
      .sort((a, b) => a.granted_at.localeCompare(b.granted_at) || a.id.localeCompare(b.id));
    return HttpResponse.json({ items });
  }),

  http.post('/api/v1/admin/grants', async ({ request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    if (roleOf(auth) !== 'admin') return refused();
    if (mockState.stepUpRequired) return stepUp();
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const { user_id: userId, data_class: dataClass, reason, expires_at: expires } = body;
    if (typeof dataClass !== 'string' || !CLASSES.includes(dataClass as DataClass))
      return invalid('/data_class', 'Unknown data class');
    const text = typeof reason === 'string' ? reason.trim() : '';
    if (text === '' || text.length > 1000)
      return invalid('/reason', 'Enter a reason of 1 to 1000 characters');
    if (expires != null && (typeof expires !== 'string' || !(Date.parse(expires) > Date.now())))
      return invalid('/expires_at', 'The expiry must be in the future');
    const person = mockState.users.find((u) => u.id === userId);
    if (typeof userId !== 'string' || !person) return problem(404, 'not_found', 'No such person');
    const klass = dataClass as DataClass;
    if (mockState.grants.some((g) => active(g) && g.user_id === userId && g.data_class === klass))
      return problem(409, 'conflict', 'Already granted');
    const me = mockState.users.find((u) => u.id === auth.user.user.id);
    const grant: AdminGrant = {
      id: `0192f3a0-0000-7000-8000-0000000e${String(mockState.grants.length + 1).padStart(4, '0')}`,
      user_id: userId,
      data_class: klass,
      reason: text,
      granted_by: { id: auth.user.user.id, name: me?.display_name ?? auth.user.user.display_name },
      granted_at: new Date().toISOString(),
      expires_at: typeof expires === 'string' ? expires : null,
      revoked_at: null,
    };
    mockState.grants = [...mockState.grants, grant];
    return HttpResponse.json(grant, { status: 201 });
  }),

  http.patch<{ id: string }>('/api/v1/admin/grants/:id', async ({ params, request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    if (roleOf(auth) !== 'admin') return refused();
    if (mockState.stepUpRequired) return stepUp();
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    if (Object.keys(body).some((k) => k !== 'revoked'))
      return problem(400, 'unknown_field', 'Unknown member');
    if (body.revoked !== true) return invalid('/revoked', 'Only revoked: true is accepted');
    const grant = mockState.grants.find((g) => g.id === params.id);
    if (!grant) return problem(404, 'not_found', 'No such grant');
    if (grant.revoked_at !== null) return HttpResponse.json(grant);
    const revoked: AdminGrant = { ...grant, revoked_at: new Date().toISOString() };
    mockState.grants = mockState.grants.map((g) => (g.id === grant.id ? revoked : g));
    return HttpResponse.json(revoked);
  }),
];
