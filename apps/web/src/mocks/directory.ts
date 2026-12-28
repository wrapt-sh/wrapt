import type { Paths } from '@wrapt/api-client/client';
import { http, HttpResponse } from 'msw';
import { MOCK_USERS } from './fixtures';
import { authenticate, authenticateUnsafe, jsonBody, problem, roleOf } from './http';

/*
 * The Directory reads and the undo of a merge for the CRM's "Merges" section, and the purge
 * preview of Admin > Plugins (DR5c). Fictional data. The merge dialog and the candidates are not
 * mocked: they wait until records can exist without the CRM.
 */

type Peek =
  Paths['/api/v1/directory/{ref}']['get']['responses'][200]['content']['application/json'];
type Merge = Peek['merges'][number];
type Preview =
  Paths['/api/v1/plugins/{id}/purge-preview']['get']['responses'][200]['content']['application/json'];

const DAY = 86_400_000;
const mergedBy = (): string => MOCK_USERS[0]?.user.id ?? '00000000-0000-7000-8000-000000000001';

/** The merges that can still be undone, by survivor ref. */
const merges = new Map<string, Merge[]>();

function seed(): void {
  const now = Date.now();
  const make = (id: string, from: { ref: string; name: string }, purged: string[]): Merge => ({
    merge_id: id,
    from,
    at: new Date(now - 11 * DAY).toISOString(),
    by: mergedBy(),
    undo_until: new Date(now + 79 * DAY).toISOString(),
    nothing_to_restore: purged.map((name) => ({ plugin: name.toLowerCase(), name })),
  });
  merges.clear();
  merges.set('C-12', [
    make('0198a000-0000-7000-8000-000000000c31', { ref: 'C-31', name: 'Kestrel Robotics GmbH' }, [
      'Meetings',
    ]),
  ]);
  merges.set('P-214', [
    make('0198a000-0000-7000-8000-000000000219', { ref: 'P-219', name: 'Maya O.' }, []),
  ]);
}
seed();

let forced: string | undefined;

/** A test hook: the next undo is refused with this 409 `reason`. */
export function forceMockUndoRefusal(reason: string | undefined): void {
  forced = reason;
}

export function resetMockDirectory(): void {
  seed();
  forced = undefined;
}

const NAMES: Record<string, string> = { 'C-12': 'Northwind Logistics', 'P-214': 'Maya Okafor' };

const refusal = (status: number, code: string, reason: string) =>
  problem(status, code, code, { reason });

export const directoryHandlers = [
  http.get('/api/v1/directory/:ref', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const ref = String(params['ref']);
    const name = NAMES[ref];
    if (name === undefined) return problem(404, 'not_found');
    const admin = roleOf(auth) === 'admin';
    const list = (merges.get(ref) ?? []).map((m) => {
      if (admin) return m;
      const rest: Merge = { ...m };
      delete rest.undo_until;
      return rest;
    });
    const body: Peek = {
      id: '0198a000-0000-7000-8000-0000000000aa',
      ref,
      kind: ref.startsWith('C-') ? 'organization' : 'person',
      status: 'active',
      name,
      identifiers: [],
      attributes: [],
      sections: [],
      known_to: [],
      relations: [],
      people: [],
      accounts: [],
      merges: list,
      can_merge: admin,
      candidates: admin ? [] : null,
    };
    return HttpResponse.json(body);
  }),
  http.post('/api/v1/directory/:ref\\:unmerge', async ({ request, params }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    if (roleOf(auth) !== 'admin') return problem(403, 'forbidden');
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const ref = String(params['ref']);
    if (NAMES[ref] === undefined) return problem(404, 'not_found');
    if (forced !== undefined) {
      const reason = forced;
      forced = undefined;
      return refusal(409, 'conflict', reason);
    }
    const list = merges.get(ref) ?? [];
    const found = list.find((m) => m.merge_id === body['merge_id']);
    if (!found) return refusal(409, 'conflict', 'already_undone');
    merges.set(
      ref,
      list.filter((m) => m !== found),
    );
    return HttpResponse.json({
      from_ref: found.from.ref,
      into_ref: ref,
      merge_id: found.merge_id,
      kept: [],
      restored: {
        aliases: 0,
        assertions: 3,
        attributes: 0,
        graph_links: 2,
        identifiers: 2,
        relations: 1,
      },
    });
  }),
  http.get('/api/v1/plugins/:id/purge-preview', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    if (roleOf(auth) !== 'admin') return problem(403, 'forbidden');
    const id = String(params['id']);
    const body: Preview = { plugin: id, directory: PURGE[id] ?? null };
    return HttpResponse.json(body);
  }),
];

const by = (plugin: string, name: string, people: number, organizations: number) => ({
  plugin,
  name,
  people,
  organizations,
});

/** The numbers of the mockup's `DIR_PURGE`. */
const PURGE: Record<string, Preview['directory']> = {
  crm: {
    people_deleted: 1204,
    organizations_deleted: 288,
    people_kept: 96,
    organizations_kept: 24,
    kept_by: [by('web-analytics', 'Web Analytics', 71, 0), by('meetings', 'Meetings', 25, 0)],
  },
  'web-analytics': {
    people_deleted: 380,
    organizations_deleted: 41,
    people_kept: 22,
    organizations_kept: 9,
    kept_by: [by('crm', 'CRM', 15, 0), by('meetings', 'Meetings', 7, 0)],
  },
  meetings: {
    people_deleted: 190,
    organizations_deleted: 26,
    people_kept: 43,
    organizations_kept: 12,
    kept_by: [by('crm', 'CRM', 30, 0), by('web-analytics', 'Web Analytics', 13, 0)],
  },
  revenue: {
    people_deleted: 18,
    organizations_deleted: 84,
    people_kept: 0,
    organizations_kept: 41,
    kept_by: [by('crm', 'CRM', 0, 41)],
  },
  campaigns: {
    people_deleted: 64,
    organizations_deleted: 9,
    people_kept: 31,
    organizations_kept: 6,
    kept_by: [by('crm', 'CRM', 28, 0), by('meetings', 'Meetings', 3, 0)],
  },
  'product-analytics': {
    people_deleted: 55,
    organizations_deleted: 0,
    people_kept: 12,
    organizations_kept: 0,
    kept_by: [by('web-analytics', 'Web Analytics', 12, 0)],
  },
};
