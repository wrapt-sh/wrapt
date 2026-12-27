import type { Visit, VisitList } from '@wrapt/api-client/platform';
import { parseRef, refIdentity } from '@wrapt/api-client/refs';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { MOCK_USERS } from './fixtures';
import { authenticate, authenticateUnsafe, object, problem, roleOf } from './http';
import { mockState } from './state';

/**
 * The mock server's visits (home-launchpad E8, HL1): `POST /api/v1/me/visits` and
 * `GET /api/v1/me/visits`, per signed-in person, newest first, at most 200 each, in
 * `mockState.visits` (so `resetMockState` starts every test world without any). Like the server,
 * a guest is refused and an external or malformed ref is `422`; refs are not checked against the
 * mock's entities (the client resolves each one when it shows the list). `prefix` keeps one kind
 * of entity, before the limit.
 */
export function resetMockVisits(): void {
  mockState.visits.clear();
}

const KEEP = 200;

/**
 * What Maya opened before 10:00 (Berlin) on 2026-10-20, the day the Home captures freeze the clock
 * on: the mockup's Jump back in (plan HL5), newest first. A note an hour ago, a thread and a meeting
 * that morning, a board and a company the day before.
 */
const HOME_DAY_VISITS: readonly Visit[] = [
  { ref: 'N-4', visited_at: '2026-10-20T07:00:00Z' },
  { ref: 'TH-2', visited_at: '2026-10-20T06:00:00Z' },
  { ref: 'M-41', visited_at: '2026-10-20T05:00:00Z' },
  { ref: 'B-7', visited_at: '2026-10-19T06:00:00Z' },
  { ref: 'C-7', visited_at: '2026-10-19T04:00:00Z' },
];

/**
 * Seeds Maya's recent items for Home's Jump back in (HL5). Off by default, so the palette's recents
 * in every other capture stay empty; the Home captures ask for it with
 * `localStorage['wrapt.mock.homeDay'] = '1'` (`boot.ts`), and a visit she makes later goes on top.
 */
export function seedMockHomeVisits(): void {
  const maya = MOCK_USERS[0]?.user.id;
  if (maya === undefined || mockState.visits.has(maya)) return;
  mockState.visits.set(maya, [...HOME_DAY_VISITS]);
}

/** The pages Maya opened up to that moment, for the Notes captures (NTS-FR-08): eight, newest first. */
const NOTES_DAY_VISITS: readonly Visit[] = [
  { ref: 'N-14', visited_at: '2026-10-20T07:56:00Z' },
  { ref: 'N-4', visited_at: '2026-10-20T07:22:00Z' },
  { ref: 'N-12', visited_at: '2026-10-20T05:00:00Z' },
  { ref: 'N-13', visited_at: '2026-10-19T08:00:00Z' },
  { ref: 'N-8', visited_at: '2026-10-19T07:00:00Z' },
  { ref: 'N-2', visited_at: '2026-10-17T08:00:00Z' },
  { ref: 'N-10', visited_at: '2026-10-16T08:00:00Z' },
  { ref: 'N-1', visited_at: '2026-10-13T08:00:00Z' },
];

/** Seeds Maya's recent pages when a capture asks with `localStorage['wrapt.mock.notesDay'] = '1'`. */
export function seedMockNotesVisits(): void {
  const maya = MOCK_USERS[0]?.user.id;
  if (maya === undefined || mockState.visits.has(maya)) return;
  mockState.visits.set(maya, [...NOTES_DAY_VISITS]);
}

export const visitHandlers: HttpHandler[] = [
  http.post('/api/v1/me/visits', async ({ request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    if (roleOf(auth) === 'guest') return problem(403, 'forbidden');
    const body: unknown = await request.json().catch(() => null);
    const text = object(body) && typeof body.ref === 'string' ? body.ref : '';
    const parsed = parseRef(text.trim());
    if (!object(body) || Object.keys(body).some((k) => k !== 'ref') || !parsed.ok) {
      return problem(422, 'validation_failed', 'Invalid visit', {
        errors: [{ pointer: '/ref', code: 'invalid', message: 'Expected a key reference.' }],
      });
    }
    if (parsed.value.type !== 'key') {
      return problem(422, 'validation_failed', 'Invalid visit', {
        errors: [
          { pointer: '/ref', code: 'invalid', message: 'External references are not recorded.' },
        ],
      });
    }
    const ref = refIdentity(parsed.value);
    const id = auth.user.user.id;
    const list = (mockState.visits.get(id) ?? []).filter((v) => v.ref !== ref);
    list.unshift({ ref, visited_at: new Date().toISOString() });
    mockState.visits.set(id, list.slice(0, KEEP));
    return new HttpResponse(null, { status: 204 });
  }),

  http.get('/api/v1/me/visits', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    if (roleOf(auth) === 'guest') return problem(403, 'forbidden');
    const params = new URL(request.url).searchParams;
    const raw = params.get('limit');
    const limit = raw === null ? 10 : Number(raw);
    if (!Number.isInteger(limit) || limit < 1 || limit > 50) {
      return problem(400, 'invalid_query', 'Invalid query parameter `limit`');
    }
    const prefix = params.get('prefix');
    if (prefix !== null && !/^[A-Z]+$/.test(prefix)) {
      return problem(400, 'invalid_query', 'Invalid query parameter `prefix`');
    }
    const items = (mockState.visits.get(auth.user.user.id) ?? [])
      .filter((visit) => prefix === null || visit.ref.startsWith(`${prefix}-`))
      .slice(0, limit);
    return HttpResponse.json<VisitList>({ items });
  }),
];
