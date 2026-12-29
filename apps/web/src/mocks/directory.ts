import type { Paths } from '@wrapt/api-client/client';
import type { ResolvedRefDto } from '@wrapt/api-client/platform';
import { http, HttpResponse } from 'msw';
import { resolveMockCrmRef } from './crm';
import { MOCK_USERS, type MockUser } from './fixtures';
import { authenticate, authenticateUnsafe, jsonBody, object, problem, roleOf } from './http';
import { mockPluginName, mockPluginState } from './plugins';

/*
 * The Directory: the people and organizations of the mockup (`#directory/P-214`, `#directory/C-12`)
 * with what each plugin knows of them, their merge and its undo, and the purge preview of
 * Admin > Plugins (DR5c). Fictional data. A contact the CRM's mock also has opens there while the
 * CRM is on; `localStorage['wrapt.mock.plugins'] = 'crm-off'` shows every one in the panel.
 */

type Peek =
  Paths['/api/v1/directory/{ref}']['get']['responses'][200]['content']['application/json'];
type Merge = Peek['merges'][number];
type Identifier = Peek['identifiers'][number];
type Source = Identifier['sources'][number];
type MergeDone =
  Paths['/api/v1/directory/{ref}:merge']['post']['responses'][200]['content']['application/json'];
type Preview =
  Paths['/api/v1/plugins/{id}/purge-preview']['get']['responses'][200]['content']['application/json'];

/** What the mock keeps; the answer adds the plugins' states and hides what the reader may not see. */
interface Contact {
  ref: string;
  name: string;
  /** Plugin ids, in the order they are shown. */
  knownTo: string[];
  identifiers: { kind: string; label?: string; value: string; class?: string; sources: Source[] }[];
  worksAt?: { ref: string; sources: Source[] };
  accounts?: { value: string; sources: Source[] }[];
  billing?: boolean;
  duplicates?: string[];
  merges: Merge[];
}

const DAY = 86_400_000;
const WINDOW_DAYS = 90;
const mergedBy = (): string => MOCK_USERS[0]?.user.id ?? '00000000-0000-7000-8000-000000000001';

const from = (plugin: string, method: string, since: string): Source => ({
  plugin,
  name: mockPluginName(plugin),
  state: 'enabled',
  method,
  since: `${since}T09:00:00Z`,
});

/** The merges that can still be undone, 11 days old. */
function seededMerge(id: string, into: { ref: string; name: string }, purged: string[]): Merge {
  const now = Date.now();
  return {
    merge_id: id,
    from: into,
    at: new Date(now - 11 * DAY).toISOString(),
    by: mergedBy(),
    undo_until: new Date(now + (WINDOW_DAYS - 11) * DAY).toISOString(),
    nothing_to_restore: purged.map((name) => ({ plugin: name.toLowerCase(), name })),
  };
}

const seed = (): Contact[] => [
  {
    ref: 'P-214',
    name: 'Maya Okafor',
    knownTo: ['crm', 'web-analytics', 'meetings'],
    identifiers: [
      {
        kind: 'email',
        value: 'maya.okafor@northwind.example',
        sources: [
          from('web-analytics', 'form', '2026-11-03'),
          from('meetings', 'meeting', '2026-11-12'),
        ],
      },
      {
        kind: 'web-analytics.product_user',
        label: 'Product user',
        value: 'toucan:u_4812',
        sources: [from('web-analytics', 'product_trait', '2026-11-05')],
      },
      {
        kind: 'email',
        value: 'billing@northwind.example',
        class: 'revenue',
        sources: [from('revenue', 'stripe_metadata', '2026-11-05')],
      },
    ],
    worksAt: { ref: 'C-12', sources: [from('meetings', 'domain_exact', '2026-11-12')] },
    duplicates: ['P-301'],
    merges: [
      seededMerge('0198a000-0000-7000-8000-000000000219', { ref: 'P-219', name: 'Maya O.' }, []),
    ],
  },
  {
    ref: 'P-301',
    name: 'Maya Okafor',
    knownTo: ['web-analytics'],
    identifiers: [
      {
        kind: 'email',
        value: 'maya.o@mailbox.example',
        sources: [from('web-analytics', 'form', '2026-11-20')],
      },
    ],
    duplicates: ['P-214'],
    merges: [],
  },
  {
    ref: 'P-233',
    name: 'Tomas Brandt',
    knownTo: ['meetings'],
    identifiers: [
      {
        kind: 'email',
        value: 'tomas.brandt@northwind.example',
        sources: [from('meetings', 'meeting', '2026-11-12')],
      },
    ],
    worksAt: { ref: 'C-12', sources: [from('meetings', 'domain_exact', '2026-11-12')] },
    merges: [],
  },
  {
    ref: 'C-12',
    name: 'Northwind Trading',
    knownTo: ['crm', 'meetings', 'revenue', 'web-analytics'],
    identifiers: [
      {
        kind: 'domain',
        value: 'northwind.example',
        sources: [
          from('crm', 'manual', '2026-10-02'),
          from('meetings', 'domain_exact', '2026-11-12'),
        ],
      },
      {
        kind: 'revenue.stripe_customer',
        label: 'Stripe customer',
        value: 'acct_1:cus_Q8x71',
        class: 'revenue',
        sources: [from('revenue', 'stripe_metadata', '2026-10-05')],
      },
    ],
    accounts: [
      {
        value: 'toucan:ws_88',
        sources: [from('web-analytics', 'product_trait', '2026-11-05')],
      },
    ],
    billing: true,
    merges: [
      seededMerge(
        '0198a000-0000-7000-8000-000000000c31',
        { ref: 'C-31', name: 'Kestrel Robotics GmbH' },
        ['Meetings'],
      ),
    ],
  },
];

const contacts = new Map<string, Contact>();
/** A merged-away contact by its key: the survivor. */
const mergedInto = new Map<string, string>();
/** What both contacts were before a merge made here, by merge id. */
const before = new Map<string, [Contact, Contact]>();
let forced: { action: 'merge' | 'unmerge'; reason: string } | undefined;

/** A test hook: the next undo is refused with this 409 `reason`. */
export function forceMockUndoRefusal(reason: string | undefined): void {
  forced = reason === undefined ? undefined : { action: 'unmerge', reason };
}

/** A test hook: the next merge is refused with this 409 `reason`. */
export function forceMockMergeRefusal(reason: string): void {
  forced = { action: 'merge', reason };
}

export function resetMockDirectory(): void {
  contacts.clear();
  for (const contact of seed()) contacts.set(contact.ref, contact);
  mergedInto.clear();
  before.clear();
  forced = undefined;
}
resetMockDirectory();

const kindOf = (ref: string): 'person' | 'organization' =>
  ref.startsWith('C-') ? 'organization' : 'person';

const withState = (sources: readonly Source[]): Source[] =>
  sources.map((s) => ({ ...s, state: mockPluginState(s.plugin) }));

const related = (ref: string) => ({ ref, name: contacts.get(ref)?.name ?? null });

/** The answer for one reader: a member gets no undo, no duplicates and nothing of Revenue. */
function view(contact: Contact, user: MockUser, admin: boolean): Peek {
  const holds = (id: string | undefined) =>
    id === undefined || (user.dataClasses as readonly string[]).includes(id);
  const seen = new Set<string>();
  return {
    id: '0198a000-0000-7000-8000-0000000000aa',
    ref: contact.ref,
    kind: kindOf(contact.ref),
    status: 'active',
    name: contact.name,
    identifiers: contact.identifiers.map((i) => {
      const primary = !seen.has(i.kind);
      seen.add(i.kind);
      const shown = holds(i.class);
      return {
        kind: i.kind,
        label: i.label ?? null,
        value: shown ? i.value : null,
        primary,
        hidden: shown ? null : { needs: [i.class ?? ''] },
        sources: withState(i.sources),
      };
    }),
    attributes: [],
    sections:
      contact.billing && holds('revenue') && mockPluginState('revenue') === 'enabled'
        ? [
            {
              id: 'revenue.billing',
              plugin: 'revenue',
              name: mockPluginName('revenue'),
              title: 'Billing',
              available: true,
              fields: [
                { id: 'plan', label: 'Plan', value: { type: 'text', value: 'Team, 24 seats' } },
                {
                  id: 'mrr',
                  label: 'MRR',
                  value: { type: 'money', minor: 64_000, currency: 'usd' },
                },
              ],
            },
          ]
        : [],
    known_to: contact.knownTo.map((plugin) => ({
      plugin,
      name: mockPluginName(plugin),
      state: mockPluginState(plugin),
    })),
    relations: contact.worksAt
      ? [
          {
            kind: 'works_at',
            target: related(contact.worksAt.ref),
            sources: withState(contact.worksAt.sources),
          },
        ]
      : [],
    people: [...contacts.values()]
      .filter((c) => c.worksAt?.ref === contact.ref && !mergedInto.has(c.ref))
      .map((c) => related(c.ref)),
    accounts: (contact.accounts ?? []).map((a) => ({
      value: a.value,
      hidden: null,
      sources: withState(a.sources),
      attributes: [],
    })),
    merged_into: null,
    merges: contact.merges.map((m) => {
      if (admin) return m;
      const rest: Merge = { ...m };
      delete rest.undo_until;
      return rest;
    }),
    can_merge: admin,
    candidates: admin
      ? (contact.duplicates ?? [])
          .filter((ref) => contacts.has(ref) && !mergedInto.has(ref))
          .map((ref) => ({ ...related(ref), evidence: ['same_name'] }))
      : null,
  };
}

/** Both records become one; the survivor's value stays where nothing was chosen. */
function merge(loser: Contact, survivor: Contact, choices: Record<string, unknown>): MergeDone {
  const id = crypto.randomUUID();
  before.set(id, [loser, survivor]);
  const undoUntil = new Date(Date.now() + WINDOW_DAYS * DAY).toISOString();
  const named = choices['name'] ?? choices['display_name'];
  const loserFirst = choices['primary_email'] === 'from';
  contacts.set(survivor.ref, {
    ...survivor,
    name: named === 'from' ? loser.name : survivor.name,
    knownTo: [...new Set([...survivor.knownTo, ...loser.knownTo])],
    identifiers: loserFirst
      ? [...loser.identifiers, ...survivor.identifiers]
      : [...survivor.identifiers, ...loser.identifiers],
    merges: [
      {
        merge_id: id,
        from: { ref: loser.ref, name: loser.name },
        at: new Date().toISOString(),
        by: mergedBy(),
        undo_until: undoUntil,
        nothing_to_restore: [],
      },
      ...survivor.merges,
    ],
  });
  mergedInto.set(loser.ref, survivor.ref);
  return { merge_id: id, from_ref: loser.ref, into_ref: survivor.ref, undo_until: undoUntil };
}

/**
 * Where a `P-` or `C-` ref opens (the server's one answer, ADR-0126 section 8): the CRM's page
 * while the CRM is on and has it, else the panel, else nowhere.
 */
export function resolveMockContactRef(ref: string, user: MockUser): ResolvedRefDto | undefined {
  const key = ref.toUpperCase();
  if (!/^[CP]-\d+$/.test(key)) return undefined;
  const crmOn = mockPluginState('crm') === 'enabled';
  const nowhere: ResolvedRefDto = {
    ref: key,
    canonical_ref: key,
    id: null,
    module: null,
    entity_type: null,
    title: null,
    chip_state: null,
    state: 'unavailable',
    url: null,
  };
  const survivor = mergedInto.get(key);
  if (survivor !== undefined)
    return {
      ...nowhere,
      canonical_ref: survivor,
      module: 'directory',
      entity_type: kindOf(key),
      chip_state: 'merged',
      state: 'merged',
    };
  const inCrm = crmOn ? resolveMockCrmRef(key, user.user.id) : undefined;
  if (inCrm) return inCrm;
  const contact = user.role === 'guest' ? undefined : contacts.get(key);
  if (contact)
    return {
      ...nowhere,
      id: '0198a000-0000-7000-8000-0000000000aa',
      module: 'directory',
      entity_type: kindOf(key),
      title: contact.name,
      state: 'active',
      url: `/?peek=${key}`,
    };
  return crmOn ? undefined : nowhere;
}

const refusal = (status: number, code: string, reason: string) =>
  problem(status, code, code, { reason });

/** The refusal a test asked for, once. */
function takeForced(action: 'merge' | 'unmerge'): Response | undefined {
  if (forced?.action !== action) return undefined;
  const { reason } = forced;
  forced = undefined;
  return refusal(409, 'conflict', reason);
}

export const directoryHandlers = [
  http.get('/api/v1/directory/:ref', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const contact = contacts.get(String(params['ref']));
    if (contact === undefined || mergedInto.has(contact.ref)) return problem(404, 'not_found');
    return HttpResponse.json(view(contact, auth.user, roleOf(auth) === 'admin'));
  }),
  http.post('/api/v1/directory/:ref\\:merge', async ({ request, params }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    if (roleOf(auth) !== 'admin') return problem(403, 'forbidden');
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const survivor = contacts.get(String(params['ref']));
    const loser = contacts.get(String(body['from']));
    if (!survivor || !loser) return problem(404, 'not_found');
    if (loser === survivor || kindOf(loser.ref) !== kindOf(survivor.ref))
      return problem(422, 'validation_failed');
    const refused = takeForced('merge');
    if (refused) return refused;
    if (mergedInto.has(loser.ref) || mergedInto.has(survivor.ref))
      return refusal(409, 'conflict', 'status');
    return HttpResponse.json(
      merge(loser, survivor, object(body['choices']) ? body['choices'] : {}),
    );
  }),
  http.post('/api/v1/directory/:ref\\:unmerge', async ({ request, params }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    if (roleOf(auth) !== 'admin') return problem(403, 'forbidden');
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const contact = contacts.get(String(params['ref']));
    if (contact === undefined) return problem(404, 'not_found');
    const refused = takeForced('unmerge');
    if (refused) return refused;
    const found = contact.merges.find((m) => m.merge_id === body['merge_id']);
    if (!found) return refusal(409, 'conflict', 'already_undone');
    const [loser, survivor] = before.get(found.merge_id) ?? [undefined, contact];
    if (loser) {
      contacts.set(loser.ref, loser);
      mergedInto.delete(loser.ref);
    }
    contacts.set(contact.ref, {
      ...survivor,
      merges: contact.merges.filter((m) => m !== found),
    });
    return HttpResponse.json({
      from_ref: found.from.ref,
      into_ref: contact.ref,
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
