import { http, HttpResponse, type HttpHandler } from 'msw';

/**
 * The way back on a new local Wrapt (OV4g, `/auth/setup/move-in`): the setup entry's own routes,
 * not in OpenAPI. The scenario is the storage key `wrapt.mock.movein`:
 *
 * - default (`walk`): after the address is sent, every read moves one state on:
 *   `dialing`, `connected`, `receiving`, `ready`;
 * - `dialing`, `connected`, `receiving`, `ready`, `committed`: after the address is sent, every
 *   read answers that state;
 * - `resume-dialing`, `resume-connected`, `resume-receiving`, `resume-ready`: a dialer was
 *   started before, so the page opens on the wait;
 * - `address-error`: the dialer cannot reach the server and says so;
 * - `refuse-admin`, `refuse-active`, `refuse-source`: the address is refused (an administrator
 *   exists, another dialer runs, the address is not an address); `refuse-local`: not this
 *   computer.
 */

export const MOCK_MOVE_IN_KEY = 'wrapt.mock.movein';
const SOURCE = 'https://wrapt.northwind.example';
export const MOCK_MOVE_IN_CODE = 'wsetup_Q27HkRVn4xLpD38FwTZc6M';
const WALK = ['dialing', 'connected', 'receiving', 'ready'] as const;
const noStore = { 'Cache-Control': 'no-store' };

let started = false;
let source = SOURCE;
let reads = 0;

/** Tests: forgets a started dialer. */
export function resetMockMoveIn(): void {
  started = false;
  source = SOURCE;
  reads = 0;
}

function scenario(): string {
  try {
    return globalThis.localStorage.getItem(MOCK_MOVE_IN_KEY) ?? 'walk';
  } catch {
    return 'walk';
  }
}

const refused = (status: number, error: string) =>
  HttpResponse.json({ error }, { status, headers: noStore });

const view = (state: string, error: string | null = null) =>
  HttpResponse.json(
    {
      state,
      source: state === 'none' ? null : source,
      last_error: error,
      started_at: state === 'none' ? null : '2026-10-20T10:00:00Z',
    },
    { headers: noStore },
  );

export const moveInHandlers: HttpHandler[] = [
  http.get('/auth/setup/move-in', () => {
    const name = scenario();
    if (name === 'refuse-local') return refused(403, 'not_local');
    if (name.startsWith('resume-')) {
      started = true;
      return view(name.slice('resume-'.length));
    }
    if (!started) return view('none');
    if (name === 'address-error') {
      return view('dialing', `${source} did not answer. This computer keeps trying.`);
    }
    if (name === 'walk') {
      const state = WALK[Math.min(reads, WALK.length - 1)] ?? 'ready';
      reads += 1;
      return view(state);
    }
    return view(name);
  }),
  http.post('/auth/setup/move-in', async ({ request }) => {
    const name = scenario();
    if (name === 'refuse-local') return refused(403, 'not_local');
    if (name === 'refuse-admin') return refused(409, 'admin_exists');
    if (name === 'refuse-active') return refused(409, 'dialer_active');
    if (name === 'refuse-source') return refused(422, 'invalid_source');
    const body: unknown = await request.json().catch(() => null);
    const given =
      typeof body === 'object' && body !== null ? (body as { source?: unknown }).source : null;
    if (typeof given !== 'string' || given === '') return refused(400, 'invalid_request');
    started = true;
    source = given;
    reads = 0;
    return HttpResponse.json({ code: MOCK_MOVE_IN_CODE }, { headers: noStore });
  }),
  http.post('/auth/setup/move-in\\:stop', () => {
    if (scenario() === 'refuse-local') return refused(403, 'not_local');
    started = false;
    reads = 0;
    return view('stopped');
  }),
];
