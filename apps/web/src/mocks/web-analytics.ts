import type {
  AnalyticsProperty,
  ChannelPredicate,
  ChannelRule,
  ChannelRules,
  ChannelRuleVersion,
  ConsentMode,
  EventsTab,
  EventsTabEvent,
  Goal,
  GoalDefinition,
  GoalMetricRef,
  LiveEvent,
  Overview,
  SessionRebuild,
  VirtualEvent,
  VirtualEventRule,
  WebProperty,
} from '@wrapt/api-client/platform';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { MOCK_USERS } from './fixtures';
import { buildOverview } from './web-overview';
import { companyHandlers, resetMockCompanies } from './web-companies';
import {
  authenticate,
  authenticateUnsafe,
  etag,
  expectedVersion,
  jsonBody,
  object,
  problem,
  roleOf,
  versionConflict,
  type Authed,
} from './http';

/*
 * `/api/v1/web/properties*` for `pnpm dev:mock` and the tests (DT5a A9/A10): the property
 * summaries, goals and virtual events as the backend validates them (422 JSON pointers, 409
 * `slug_in_use` and `in_use`, 412 on a stale `If-Match`). A guest sees 404. The admin side
 * (DT5a A11/A12) serves `/analytics/properties*` (admins only: 403 for others) and the channel
 * rules of each property. Fictional data (`.example` domains, documentation IP ranges).
 */

export interface MockWeb {
  properties: WebProperty[];
  goals: Goal[];
  events: VirtualEvent[];
  /** Per property: goals and events are kept in one list each and tagged here. */
  owner: Map<string, string>;
  /** The admin view of the properties (`/analytics/properties`), keyed like `properties`. */
  admin: AnalyticsProperty[];
  /** Per property: the saved channel rule sets, newest first. */
  rules: Map<string, ChannelRuleVersion[]>;
  /** Per property: the session rebuilds, newest first. */
  rebuilds: Map<string, SessionRebuild[]>;
  writes: { method: string; path: string; ifMatch: string | null; body: unknown }[];
  /** Property slugs whose Overview has no data yet (the empty state). */
  noData: Set<string>;
  /** What `GET .../live` answers: visitors in the last 5 minutes and the busiest page. */
  live: { now: number; top: { path: string; visitors: number } | null };
  /** Events seen in the last 7 days that are not virtual events (the Events tab). */
  seen: Omit<EventsTabEvent, 'title' | 'match' | 'first_seen'>[];
  /** Per goal slug: sessions that reached it in the last 7 days. */
  sessions: Map<string, number>;
  /** Per goal slug: its catalog metrics with their usages. */
  metrics: Map<string, GoalMetricRef[]>;
  /** Per virtual event slug: occurrences in the last 7 days. */
  virtualCounts: Map<string, number>;
  /** The live feed, oldest first; the cursor is the number of events already served. */
  feed: LiveEvent[];
  /** Whose data the countries of visits come from; the default server does not say. */
  countrySource: 'db_ip' | 'other' | 'none' | undefined;
}

const WHEN = '2026-10-20T09:00:00Z';
let counter = 0;
const nextId = (): string => `00000000-0000-7000-8000-${String(++counter).padStart(12, '0')}`;
const MAYA = MOCK_USERS[0]?.user.id ?? '';

const stamp = {
  created_at: WHEN,
  created_by: MAYA,
  updated_at: WHEN,
  updated_by: MAYA,
};

function initialProperties(): WebProperty[] {
  return [
    {
      slug: 'acme-site',
      name: 'Acme site',
      kind: 'web',
      namespace: 'acme',
      timezone: 'Europe/Berlin',
      browser_key: 'bk_acme_site_0001',
      hosts: [
        { host: 'acme.example', environment: 'production' },
        { host: 'staging.acme.example', environment: 'staging' },
      ],
      consent_policy: {
        version: 1,
        default_mode: 'full',
        modes: { EEA: 'consent_required', FR: 'exempt_measurement' },
      },
    },
    {
      slug: 'acme-api',
      name: 'Acme API',
      kind: 'server',
      namespace: 'acme',
      timezone: 'UTC',
      browser_key: null,
      hosts: [],
      consent_policy: { version: 1, default_mode: 'full', modes: {} },
    },
  ];
}

const ve = (
  slug: string,
  name: string,
  event: VirtualEvent['event'],
  rules: VirtualEventRule[],
): VirtualEvent => ({
  slug,
  name,
  description: '',
  event,
  rules,
  matches: { event, filters: [] },
  version: 1,
  archived_at: null,
  ...stamp,
});

const goal = (
  slug: string,
  name: string,
  kind: Goal['kind'],
  definition: GoalDefinition,
): Goal => ({
  slug,
  name,
  description: '',
  kind,
  definition,
  matches: { event: '$pageview', filters: [] },
  version: 1,
  archived_at: null,
  ...stamp,
});

function initial(): Pick<MockWeb, 'properties' | 'goals' | 'events' | 'owner'> {
  const events = [
    ve('pricing_billing_toggle', 'Pricing billing toggle', '$click', [
      { field: 'data_track', op: 'eq', value: 'billing-toggle' },
      { field: 'path', op: 'eq', value: '/pricing' },
    ]),
    ve('webinar_signup', 'Webinar signup', '$form_submit', [
      { field: 'form_id', op: 'eq', value: 'webinar' },
    ]),
  ];
  const goals = [
    goal('read_docs', 'Read the docs', 'path', { pattern: '/docs/*' }),
    goal('signed_up_team', 'Signed up on Team', 'event', {
      event: 'signup_completed',
      filters: [{ field: 'properties.plan', op: 'eq', value: 'team' }],
    }),
    goal('billing_toggle_goal', 'Looked at billing options', 'virtual_event', {
      virtual_event: 'pricing_billing_toggle',
    }),
  ];
  const owner = new Map<string, string>();
  for (const item of [...events, ...goals]) owner.set(item.slug, 'acme-site');
  return { properties: initialProperties(), goals, events, owner };
}

// ---- the admin side: properties, keys and channel rules -----------------------------------

const pred = (
  field: ChannelPredicate['field'],
  op: ChannelPredicate['op'],
  values?: string[],
): ChannelPredicate => (values ? { field, op, values } : { field, op });

/** The built-in version 1 (WEB-FR-23), as the backend's `default_v1`. */
export function defaultChannelRules(): ChannelRule[] {
  return [
    {
      channel: 'Paid Search',
      when: [
        [pred('click_id_type', 'in', ['gclid', 'gbraid', 'wbraid', 'msclkid'])],
        [pred('utm_medium', 'in', ['cpc', 'ppc', 'paid_search'])],
      ],
    },
    {
      channel: 'Paid Social',
      when: [
        [pred('click_id_type', 'in', ['fbclid', 'li_fat_id', 'ttclid', 'twclid', 'rdt_cid'])],
        [pred('utm_medium', 'in', ['paid_social', 'social_paid'])],
      ],
    },
    { channel: 'Display', when: [[pred('utm_medium', 'in', ['display', 'banner', 'cpm'])]] },
    {
      channel: 'Email',
      when: [[pred('utm_medium', 'in', ['email'])], [pred('referrer_class', 'in', ['email'])]],
    },
    { channel: 'Affiliates', when: [[pred('utm_medium', 'in', ['affiliate'])]] },
    {
      channel: 'AI Assistants',
      when: [
        [pred('referrer_class', 'in', ['ai_assistant'])],
        [pred('referrer_domain', 'domain_in', ['chatgpt.com', 'perplexity.ai', 'claude.ai'])],
      ],
    },
    { channel: 'Organic Search', when: [[pred('referrer_class', 'in', ['search'])]] },
    {
      channel: 'Organic Social',
      when: [[pred('referrer_class', 'in', ['social'])], [pred('utm_medium', 'in', ['social'])]],
    },
    {
      channel: 'Referral',
      when: [
        [pred('referrer_domain', 'not_empty'), pred('referrer_class', 'not_in', ['internal'])],
      ],
    },
    {
      channel: 'Direct',
      when: [
        [
          pred('referrer_domain', 'empty'),
          pred('utm_source', 'empty'),
          pred('utm_medium', 'empty'),
          pred('utm_campaign', 'empty'),
        ],
      ],
    },
  ];
}

const defaultVersion = (): ChannelRuleVersion => ({
  version: 1,
  is_default: true,
  active: true,
  rules: defaultChannelRules(),
});

function initialAdmin(): AnalyticsProperty[] {
  const base = {
    created_at: WHEN,
    updated_at: WHEN,
    version: 1,
    cookie_domain: null,
    internal_networks: ['203.0.113.0/24'],
  };
  return [
    {
      ...base,
      id: 1,
      slug: 'acme-site',
      name: 'Acme site',
      kind: 'web',
      namespace: 'acme',
      timezone: 'Europe/Berlin',
      cookie_domain: 'acme.example',
      hosts: [
        { host: 'acme.example', environment: 'production' },
        { host: 'staging.acme.example', environment: 'staging' },
      ],
      browser_keys: [{ key: 'bk_acme_site_0001', created_at: WHEN, expires_at: null }],
      write_keys: [
        { id: nextId(), label: 'default', created_at: WHEN, revoked_at: null },
        {
          id: nextId(),
          label: 'billing-service',
          created_at: WHEN,
          revoked_at: '2026-10-22T10:00:00Z',
        },
      ],
      consent_policy: {
        version: 1,
        created_at: WHEN,
        default_mode: 'full',
        modes: { EEA: 'consent_required', FR: 'exempt_measurement' },
      },
    },
    {
      ...base,
      id: 2,
      slug: 'acme-api',
      name: 'Acme API',
      kind: 'server',
      namespace: 'acme',
      timezone: 'UTC',
      internal_networks: [],
      hosts: [],
      browser_keys: [],
      write_keys: [{ id: nextId(), label: 'default', created_at: WHEN, revoked_at: null }],
      consent_policy: { version: 1, created_at: WHEN, default_mode: 'full', modes: {} },
    },
  ];
}

function initialLive(): MockWeb['live'] {
  return { now: 23, top: { path: '/pricing', visitors: 4 } };
}

const SEEN_AT = '2026-10-28T09:00:00Z';
const seenEvent = (
  name: string,
  kind: EventsTabEvent['kind'],
  count_7d: number,
  description = '',
  goals: string[] = [],
): MockWeb['seen'][number] => ({
  name,
  kind,
  description,
  count_7d,
  last_seen: SEEN_AT,
  goals,
});

function initialEvents(): Pick<
  MockWeb,
  'seen' | 'sessions' | 'metrics' | 'virtualCounts' | 'feed'
> {
  const live = (n: number, event: string, path: string, country: string): LiveEvent => ({
    uuid: `00000000-0000-7000-9000-${String(n).padStart(12, '0')}`,
    timestamp: new Date(Date.UTC(2026, 9, 28, 9, 0, n)).toISOString(),
    event,
    path,
    country,
    device_type: n % 2 === 0 ? 'mobile' : 'desktop',
    referrer_domain: n % 3 === 0 ? 'search.example' : '',
  });
  return {
    seen: [
      seenEvent('$pageview', 'auto', 12480),
      seenEvent('$click', 'auto', 3120),
      seenEvent('$form_submit', 'auto', 96),
      seenEvent('signup_started', 'custom', 340, 'A visitor opened the signup form'),
      seenEvent('signup_completed', 'custom', 180, 'A visitor finished the signup form', [
        'signed_up_team',
      ]),
    ],
    sessions: new Map([
      ['read_docs', 412],
      ['signed_up_team', 64],
      ['billing_toggle_goal', 150],
    ]),
    metrics: new Map([
      [
        'signed_up_team',
        [
          {
            key: 'MET-3',
            title: 'Signed up on Team',
            unit: 'session',
            version: 1,
            usages: [
              {
                entity_type: 'experiment',
                key: 'AB-14',
                kind: 'about',
                title: 'Pricing page: annual billing as the default',
              },
            ],
          },
        ],
      ],
    ]),
    virtualCounts: new Map([['pricing_billing_toggle', 212]]),
    feed: [
      live(1, '$pageview', '/', 'US'),
      live(2, '$pageview', '/pricing', 'DE'),
      live(3, '$click', '/pricing', 'DE'),
      live(4, 'signup_started', '/signup', 'GB'),
      live(5, '$pageview', '/docs/quickstart', 'FR'),
    ],
  };
}

export const mockWeb: MockWeb = {
  ...initial(),
  ...initialEvents(),
  admin: initialAdmin(),
  rules: new Map([['acme-site', [defaultVersion()]]]),
  rebuilds: new Map(),
  writes: [],
  noData: new Set(),
  live: initialLive(),
  countrySource: undefined,
};

export function resetMockWeb(): void {
  Object.assign(mockWeb, initial());
  mockWeb.admin = initialAdmin();
  mockWeb.rules = new Map([['acme-site', [defaultVersion()]]]);
  mockWeb.rebuilds = new Map();
  mockWeb.writes = [];
  mockWeb.noData = new Set();
  mockWeb.live = initialLive();
  mockWeb.countrySource = undefined;
  Object.assign(mockWeb, initialEvents());
  resetMockCompanies();
}

// ---- helpers -----------------------------------------------------------------------------

const notFound = () => problem(404, 'not_found', 'Not found');
const SLUG = /^[a-z][a-z0-9_]{0,63}$/;
const EVENT_NAME = /^[$a-z][a-z0-9_]{0,63}$/;
const OPS = ['eq', 'neq', 'contains', 'not_contains', 'starts_with'];
const RULE_FIELDS = ['data_track', 'el_id', 'text', 'form_id', 'link_host', 'link_path', 'path'];

type FieldProblem = [pointer: string, code: string, message: string];

function invalid(errors: FieldProblem[]): Response {
  return problem(422, 'validation_failed', 'Validation failed', {
    detail: `${String(errors.length)} field(s) are invalid.`,
    errors: errors.map(([pointer, code, message]) => ({ pointer, code, message })),
  });
}

const isString = (v: unknown): v is string => typeof v === 'string';

function checkText(
  errors: FieldProblem[],
  body: Record<string, unknown>,
  { slug, max }: { slug: boolean; max: number },
): void {
  const name = body['name'];
  if (!isString(name) || name.trim() === '' || name.length > 120)
    errors.push(['/name', 'invalid', 'Use 1 to 120 characters.']);
  const description = body['description'];
  if (description !== undefined && (!isString(description) || description.length > max))
    errors.push(['/description', 'too_long', `Use at most ${String(max)} characters.`]);
  if (slug) {
    const value = body['slug'];
    if (!isString(value) || !SLUG.test(value))
      errors.push(['/slug', 'invalid', 'Use a lower-case slug such as signed_up.']);
  }
}

function checkValue(errors: FieldProblem[], pointer: string, value: unknown): void {
  if (!isString(value) || value === '' || value.length > 200)
    errors.push([pointer, 'invalid', 'Use 1 to 200 characters.']);
}

function checkRules(errors: FieldProblem[], rules: unknown): void {
  if (!Array.isArray(rules) || rules.length < 1 || rules.length > 10) {
    errors.push(['/rules', 'invalid', 'Use 1 to 10 rules.']);
    return;
  }
  rules.forEach((rule: unknown, i) => {
    const at = `/rules/${String(i)}`;
    if (!object(rule)) return errors.push([at, 'invalid', 'A rule is an object.']);
    if (!isString(rule['field']) || !RULE_FIELDS.includes(rule['field']))
      errors.push([`${at}/field`, 'invalid', 'Choose a field.']);
    if (!isString(rule['op']) || !OPS.includes(rule['op']))
      errors.push([`${at}/op`, 'invalid', 'Choose an operator.']);
    checkValue(errors, `${at}/value`, rule['value']);
  });
}

function checkDefinition(
  errors: FieldProblem[],
  kind: unknown,
  definition: unknown,
  property: string,
) {
  const at = '/definition';
  if (!object(definition)) return errors.push([at, 'invalid', 'Add a definition.']);
  if (kind === 'event') {
    if (!isString(definition['event']) || !EVENT_NAME.test(definition['event']))
      errors.push([`${at}/event`, 'invalid', 'Use an event name such as signup_completed.']);
    const filters = definition['filters'] ?? [];
    if (!Array.isArray(filters) || filters.length > 10)
      return errors.push([`${at}/filters`, 'invalid', 'Use at most 10 filters.']);
    filters.forEach((f: unknown, i) => {
      const p = `${at}/filters/${String(i)}`;
      if (!object(f)) return errors.push([p, 'invalid', 'A filter is an object.']);
      const field = f['field'];
      if (!isString(field) || !/^(path|host|properties\.[a-z_$][a-z0-9_]{0,63})$/.test(field))
        errors.push([`${p}/field`, 'invalid', 'Use path, host or properties.<key>.']);
      if (!isString(f['op']) || !OPS.includes(f['op']))
        errors.push([`${p}/op`, 'invalid', 'Choose an operator.']);
      checkValue(errors, `${p}/value`, f['value']);
    });
  } else if (kind === 'path') {
    const pattern = definition['pattern'];
    if (!isString(pattern) || !/^\/[^*]*\*?$/.test(pattern))
      errors.push([`${at}/pattern`, 'invalid', 'Use an exact path or a prefix ending in *.']);
  } else if (kind === 'virtual_event') {
    const slug = definition['virtual_event'];
    const found = mockWeb.events.find(
      (e) => e.slug === slug && mockWeb.owner.get(e.slug) === property && e.archived_at == null,
    );
    if (!found) errors.push([`${at}/virtual_event`, 'invalid', 'Choose a live virtual event.']);
  } else errors.push(['/kind', 'invalid', 'Choose a kind.']);
}

function guard(request: Request, write: boolean): Authed | Response {
  const auth = write ? authenticateUnsafe(request) : authenticate();
  if (auth instanceof Response) return auth;
  return roleOf(auth) === 'guest' ? notFound() : auth;
}

async function log(request: Request): Promise<unknown> {
  const text = await request.clone().text();
  let body: unknown;
  try {
    body = text === '' ? undefined : (JSON.parse(text) as unknown);
  } catch {
    body = undefined;
  }
  mockWeb.writes.push({
    method: request.method,
    path: new URL(request.url).pathname,
    ifMatch: request.headers.get('If-Match'),
    body,
  });
  return body;
}

const hasProperty = (slug: string): boolean => mockWeb.properties.some((p) => p.slug === slug);

type Item = Goal | VirtualEvent;

function listOf<T extends Item>(all: T[], property: string, request: Request): T[] {
  const archived = new URL(request.url).searchParams.get('archived') === 'true';
  return all
    .filter((i) => mockWeb.owner.get(i.slug) === property && (i.archived_at != null) === archived)
    .sort((a, b) => a.name.localeCompare(b.name));
}

const findIn = <T extends Item>(all: T[], property: string, slug: string): T | undefined =>
  all.find((i) => i.slug === slug && mockWeb.owner.get(i.slug) === property);

function bump(item: Item): void {
  item.version += 1;
  item.updated_at = new Date().toISOString();
  item.updated_by = MAYA;
}

// ---- handlers ----------------------------------------------------------------------------

/** One resource family (goals or virtual events) over its list. */
function family<T extends Item>(
  base: string,
  all: () => T[],
  hooks: {
    create: (body: Record<string, unknown>, property: string) => T | Response;
    patch: (item: T, body: Record<string, unknown>, property: string) => Response | undefined;
    archive: (item: T, property: string) => Response | undefined;
  },
): HttpHandler[] {
  const root = `/api/v1/web/properties/:property/${base}`;
  return [
    http.post<{ property: string; slug: string }>(
      `${root}/:slug\\:archive`,
      async ({ request, params }) => {
        const auth = guard(request, true);
        if (auth instanceof Response) return auth;
        await log(request);
        const item = findIn(all(), params.property, params.slug);
        if (!item) return notFound();
        const expected = expectedVersion(request);
        if (expected instanceof Response) return expected;
        if (item.archived_at != null)
          return HttpResponse.json(item, { headers: etag(item.version) });
        if (expected !== undefined && expected !== item.version) return versionConflict(item);
        const refused = hooks.archive(item, params.property);
        if (refused) return refused;
        item.archived_at = new Date().toISOString();
        bump(item);
        return HttpResponse.json(item, { headers: etag(item.version) });
      },
    ),
    http.get<{ property: string }>(root, ({ request, params }) => {
      const auth = guard(request, false);
      if (auth instanceof Response) return auth;
      if (!hasProperty(params.property)) return notFound();
      return HttpResponse.json({ items: listOf(all(), params.property, request) });
    }),
    http.post<{ property: string }>(root, async ({ request, params }) => {
      const auth = guard(request, true);
      if (auth instanceof Response) return auth;
      await log(request);
      if (!hasProperty(params.property)) return notFound();
      const body = await jsonBody(request.clone());
      if (body instanceof Response) return body;
      const made = hooks.create(body, params.property);
      if (made instanceof Response) return made;
      all().push(made);
      mockWeb.owner.set(made.slug, params.property);
      return HttpResponse.json(made, { status: 201, headers: etag(made.version) });
    }),
    http.get<{ property: string; slug: string }>(`${root}/:slug`, ({ request, params }) => {
      const auth = guard(request, false);
      if (auth instanceof Response) return auth;
      const item = findIn(all(), params.property, params.slug);
      return item ? HttpResponse.json(item, { headers: etag(item.version) }) : notFound();
    }),
    http.patch<{ property: string; slug: string }>(`${root}/:slug`, async ({ request, params }) => {
      const auth = guard(request, true);
      if (auth instanceof Response) return auth;
      await log(request);
      const item = findIn(all(), params.property, params.slug);
      if (!item) return notFound();
      const body = await jsonBody(request.clone());
      if (body instanceof Response) return body;
      if ('slug' in body) return invalid([['/slug', 'immutable', 'The slug never changes.']]);
      const expected = expectedVersion(request);
      if (expected instanceof Response) return expected;
      if (expected === undefined) return problem(428, 'precondition_required', 'Send If-Match');
      if (expected !== item.version) return versionConflict(item);
      const refused = hooks.patch(item, body, params.property);
      if (refused) return refused;
      bump(item);
      return HttpResponse.json(item, { headers: etag(item.version) });
    }),
  ];
}

const goalHandlers = family<Goal>('goals', () => mockWeb.goals, {
  create(body, property) {
    const errors: FieldProblem[] = [];
    checkText(errors, body, { slug: true, max: 500 });
    checkDefinition(errors, body['kind'], body['definition'], property);
    if (errors.length > 0) return invalid(errors);
    const slug = String(body['slug']);
    if (mockWeb.goals.some((g) => g.slug === slug && mockWeb.owner.get(slug) === property))
      return problem(409, 'conflict', 'Conflict', {
        reason: 'slug_in_use',
        detail: 'The slug is already used in this property.',
      });
    return goal(
      slug,
      String(body['name']).trim(),
      body['kind'] as Goal['kind'],
      body['definition'] as GoalDefinition,
    );
  },
  patch(item, body, property) {
    const errors: FieldProblem[] = [];
    checkText(errors, { name: item.name, ...body }, { slug: false, max: 500 });
    const kind = body['kind'] ?? item.kind;
    if ('definition' in body || 'kind' in body)
      checkDefinition(errors, kind, body['definition'] ?? item.definition, property);
    if (errors.length > 0) return invalid(errors);
    if (isString(body['name'])) item.name = body['name'].trim();
    if (isString(body['description'])) item.description = body['description'];
    item.kind = kind as Goal['kind'];
    if (body['definition']) item.definition = body['definition'] as GoalDefinition;
    return undefined;
  },
  archive: () => undefined,
});

const eventHandlers = family<VirtualEvent>('virtual-events', () => mockWeb.events, {
  create(body, property) {
    const errors: FieldProblem[] = [];
    checkText(errors, body, { slug: true, max: 500 });
    if (body['event'] !== '$click' && body['event'] !== '$form_submit')
      errors.push(['/event', 'invalid', 'Choose an event type.']);
    checkRules(errors, body['rules']);
    if (errors.length > 0) return invalid(errors);
    const slug = String(body['slug']);
    if (mockWeb.events.some((e) => e.slug === slug && mockWeb.owner.get(slug) === property))
      return problem(409, 'conflict', 'Conflict', {
        reason: 'slug_in_use',
        detail: 'The slug is already used in this property.',
      });
    return ve(
      slug,
      String(body['name']).trim(),
      body['event'] as VirtualEvent['event'],
      body['rules'] as VirtualEventRule[],
    );
  },
  patch(item, body) {
    const errors: FieldProblem[] = [];
    checkText(errors, { name: item.name, ...body }, { slug: false, max: 500 });
    if ('event' in body && body['event'] !== '$click' && body['event'] !== '$form_submit')
      errors.push(['/event', 'invalid', 'Choose an event type.']);
    if ('rules' in body) checkRules(errors, body['rules']);
    if (errors.length > 0) return invalid(errors);
    if (isString(body['name'])) item.name = body['name'].trim();
    if (isString(body['description'])) item.description = body['description'];
    if (body['event']) item.event = body['event'] as VirtualEvent['event'];
    if (body['rules']) item.rules = body['rules'] as VirtualEventRule[];
    return undefined;
  },
  archive(item, property) {
    const used = mockWeb.goals.some(
      (g) =>
        mockWeb.owner.get(g.slug) === property &&
        g.archived_at == null &&
        g.kind === 'virtual_event' &&
        (g.definition as { virtual_event?: string }).virtual_event === item.slug,
    );
    return used
      ? problem(409, 'conflict', 'Conflict', {
          reason: 'in_use',
          detail: 'A non-archived goal still uses this virtual event.',
        })
      : undefined;
  },
});

// ---- the admin routes ----------------------------------------------------------------------

const PROP_SLUG = /^[a-z0-9-]{1,63}$/;
const CIDR = /^(?:\d{1,3}\.){3}\d{1,3}\/\d{1,2}$|^[0-9a-f:]+\/\d{1,3}$/i;
const REGION = /^(?:[A-Z]{2}|[A-Z]{2}-[A-Z0-9]{1,3}|EEA)$/;
const CONSENT_MODES: ConsentMode[] = ['consent_required', 'exempt_measurement', 'full'];
const HOST = /^(?:\*\.)?[a-z0-9]([a-z0-9.-]*[a-z0-9])?$/;
const VALUE = /^[a-z0-9._-]{1,100}$/;

/** Admin routes are for admins; everyone else gets 403 (guests 404 as elsewhere). */
function adminGuard(request: Request, write: boolean): Authed | Response {
  const auth = guard(request, write);
  if (auth instanceof Response) return auth;
  return roleOf(auth) === 'admin' ? auth : problem(403, 'forbidden', 'Admins only');
}

const adminProp = (slug: string): AnalyticsProperty | undefined =>
  mockWeb.admin.find((p) => p.slug === slug);

/** Keeps the member-facing summary (`/web/properties`) in step with the admin view. */
function syncSummary(p: AnalyticsProperty): void {
  const summary: WebProperty = {
    slug: p.slug,
    name: p.name,
    kind: p.kind,
    namespace: p.namespace,
    timezone: p.timezone,
    browser_key: p.browser_keys.find((k) => k.expires_at == null)?.key ?? null,
    hosts: p.hosts,
    consent_policy: {
      version: p.consent_policy.version,
      default_mode: p.consent_policy.default_mode,
      modes: p.consent_policy.modes,
    },
  };
  const at = mockWeb.properties.findIndex((x) => x.slug === p.slug);
  if (at < 0) mockWeb.properties.push(summary);
  else mockWeb.properties[at] = summary;
}

const touch = (p: AnalyticsProperty): void => {
  p.version += 1;
  p.updated_at = new Date().toISOString();
  syncSummary(p);
};

/** A key of its own, the same in every run: pictures show it. */
const key = (kind: string, slug: string): string =>
  `${kind}_${slug.replaceAll('-', '_')}_${String(++counter).padStart(4, '0')}`;

function checkHosts(errors: FieldProblem[], hosts: unknown): void {
  if (hosts === undefined || hosts === null) return;
  if (!Array.isArray(hosts)) return void errors.push(['/hosts', 'invalid', 'Hosts are a list.']);
  hosts.forEach((h: unknown, i) => {
    const host = object(h) ? h['host'] : undefined;
    if (!isString(host) || !HOST.test(host))
      errors.push([
        `/hosts/${String(i)}/host`,
        'invalid',
        'Use a host name such as www.shop.example.',
      ]);
  });
}

function checkNetworks(errors: FieldProblem[], nets: unknown): void {
  if (nets === undefined || nets === null) return;
  if (!Array.isArray(nets)) return void errors.push(['/internal_networks', 'invalid', 'A list.']);
  nets.forEach((n: unknown, i) => {
    if (!isString(n) || !CIDR.test(n))
      errors.push([
        `/internal_networks/${String(i)}`,
        'invalid',
        'Use a CIDR range such as 203.0.113.0/24.',
      ]);
  });
}

function checkZone(errors: FieldProblem[], zone: unknown): void {
  if (zone === undefined || zone === null) return;
  try {
    if (!isString(zone)) throw new Error('not a string');
    new Intl.DateTimeFormat('en', { timeZone: zone });
  } catch {
    errors.push(['/timezone', 'invalid', 'Use an IANA time zone such as Europe/Berlin.']);
  }
}

function checkRuleSet(errors: FieldProblem[], rules: unknown): ChannelRule[] | undefined {
  if (!Array.isArray(rules) || rules.length > 30) {
    errors.push(['/rules', 'invalid', 'A set has at most 30 rules.']);
    return undefined;
  }
  const seen: string[] = [];
  rules.forEach((rule: unknown, i) => {
    const at = `/rules/${String(i)}`;
    if (!object(rule)) return void errors.push([at, 'invalid', 'A rule is an object.']);
    const name = rule['channel'];
    if (!isString(name) || !/^[A-Za-z0-9 &/+-]{1,40}$/.test(name))
      errors.push([`${at}/channel`, 'invalid', 'Use 1 to 40 letters, digits, spaces or & / + -.']);
    else if (name.toLowerCase() === 'other' || seen.includes(name.toLowerCase()))
      errors.push([
        `${at}/channel`,
        'reserved_or_duplicate',
        'This name is reserved or used twice.',
      ]);
    else seen.push(name.toLowerCase());
    const when = rule['when'];
    if (!Array.isArray(when) || when.length < 1)
      return void errors.push([`${at}/when`, 'invalid', 'Add at least one group.']);
    when.forEach((group: unknown, g) => {
      if (!Array.isArray(group) || group.length < 1)
        return void errors.push([`${at}/when/${String(g)}`, 'invalid', 'Add a condition.']);
      group.forEach((p: unknown, k) => {
        const values = object(p) ? p['values'] : undefined;
        const op = object(p) ? p['op'] : undefined;
        if (op !== 'empty' && op !== 'not_empty') {
          if (
            !Array.isArray(values) ||
            values.length < 1 ||
            !values.every((v) => isString(v) && VALUE.test(v))
          )
            errors.push([
              `${at}/when/${String(g)}/${String(k)}/values`,
              'invalid',
              'Use lower-case values.',
            ]);
        }
      });
    });
  });
  return errors.length === 0 ? (rules as ChannelRule[]) : undefined;
}

/** A rule set without the history flag (`ChannelRules`). */
const plainRules = (v: ChannelRuleVersion): ChannelRules => ({
  version: v.version,
  is_default: v.is_default,
  rules: v.rules,
  created_at: v.created_at ?? null,
  created_by: v.created_by ?? null,
});

/** The consent policy of a new property (ADR-0068). */
const defaultPolicy = (): { default_mode: ConsentMode; modes: Record<string, ConsentMode> } => ({
  default_mode: 'full',
  modes: {
    CH: 'consent_required',
    EEA: 'consent_required',
    FR: 'exempt_measurement',
    UK: 'consent_required',
  },
});

/** A host belongs to one property, in whichever project. */
function hostTaken(hosts: unknown, own?: string): boolean {
  const wanted = new Set(
    Array.isArray(hosts) ? hosts.map((h: unknown) => (object(h) ? h['host'] : undefined)) : [],
  );
  return mockWeb.admin.some((p) => p.slug !== own && p.hosts.some((h) => wanted.has(h.host)));
}
const hostConflict = () =>
  problem(409, 'conflict', 'Conflict', {
    reason: 'conflict',
    detail: 'a host is already used by another property',
  });

const adminHandlers: HttpHandler[] = [
  http.get('/api/v1/analytics/properties', ({ request }) => {
    const auth = adminGuard(request, false);
    if (auth instanceof Response) return auth;
    // Without `project` the server reads the caller's only project; `all` names each one's home.
    const project = new URL(request.url).searchParams.get('project');
    const items =
      project === null || project === 'all'
        ? mockWeb.admin
        : mockWeb.admin.filter((p) => (p.project?.slug ?? 'default') === project);
    return HttpResponse.json({ items });
  }),
  http.post('/api/v1/analytics/properties', async ({ request }) => {
    const auth = adminGuard(request, true);
    if (auth instanceof Response) return auth;
    await log(request);
    const body = await jsonBody(request.clone());
    if (body instanceof Response) return body;
    const errors: FieldProblem[] = [];
    const slug = body['slug'];
    if (!isString(slug) || !PROP_SLUG.test(slug))
      errors.push(['/slug', 'invalid', 'Use lower-case letters, digits and hyphens.']);
    const name = body['name'];
    if (!isString(name) || name.trim() === '' || name.length > 200)
      errors.push(['/name', 'invalid', 'Use 1 to 200 characters.']);
    if (!['web', 'app', 'server'].includes(String(body['kind'])))
      errors.push(['/kind', 'invalid', 'Choose a kind.']);
    const namespace = body['namespace'];
    if (isString(namespace) && !/^[a-z0-9-]{1,63}$/.test(namespace))
      errors.push(['/namespace', 'invalid', 'Use lower-case letters, digits and hyphens.']);
    checkZone(errors, body['timezone']);
    checkHosts(errors, body['hosts']);
    checkNetworks(errors, body['internal_networks']);
    if (errors.length > 0) return invalid(errors);
    if (mockWeb.admin.some((p) => p.slug === slug))
      return problem(409, 'conflict', 'Conflict', {
        reason: 'slug_in_use',
        detail: 'The slug is already used.',
      });
    if (hostTaken(body['hosts'])) return hostConflict();
    const now = new Date().toISOString();
    const kind = body['kind'] as AnalyticsProperty['kind'];
    const made: AnalyticsProperty = {
      id: mockWeb.admin.length + 1,
      slug: String(slug),
      name: String(name).trim(),
      kind,
      namespace: isString(namespace) ? namespace : String(slug),
      timezone: isString(body['timezone']) ? body['timezone'] : 'UTC',
      cookie_domain: isString(body['cookie_domain']) ? body['cookie_domain'] : null,
      hosts: ((body['hosts'] as AnalyticsProperty['hosts'] | undefined) ?? []).map((h) => ({
        host: h.host,
        environment: h.environment ?? 'production',
      })),
      internal_networks: (body['internal_networks'] as string[] | undefined) ?? [],
      browser_keys:
        kind === 'server'
          ? []
          : [{ key: key('bk', String(slug)), created_at: now, expires_at: null }],
      write_keys: [
        {
          id: nextId(),
          label: isString(body['write_key_label']) ? body['write_key_label'] : 'default',
          created_at: now,
          revoked_at: null,
        },
      ],
      consent_policy: { version: 1, created_at: now, ...defaultPolicy() },
      created_at: now,
      updated_at: now,
      version: 1,
    };
    mockWeb.admin.push(made);
    syncSummary(made);
    if (kind === 'web') mockWeb.rules.set(made.slug, [defaultVersion()]);
    const first = made.write_keys[0];
    return HttpResponse.json(
      {
        property: made,
        write_key: {
          id: first?.id,
          label: first?.label,
          created_at: now,
          secret: key('wk', String(slug)),
        },
      },
      { status: 201, headers: etag(made.version) },
    );
  }),
  http.get<{ slug: string }>('/api/v1/analytics/properties/:slug', ({ request, params }) => {
    const auth = adminGuard(request, false);
    if (auth instanceof Response) return auth;
    const found = adminProp(params.slug);
    return found ? HttpResponse.json(found, { headers: etag(found.version) }) : notFound();
  }),
  http.patch<{ slug: string }>(
    '/api/v1/analytics/properties/:slug',
    async ({ request, params }) => {
      const auth = adminGuard(request, true);
      if (auth instanceof Response) return auth;
      await log(request);
      const found = adminProp(params.slug);
      if (!found) return notFound();
      const body = await jsonBody(request.clone());
      if (body instanceof Response) return body;
      const expected = expectedVersion(request);
      if (expected instanceof Response) return expected;
      if (expected === undefined) return problem(428, 'precondition_required', 'Send If-Match');
      if (expected !== found.version) return versionConflict(found);
      const errors: FieldProblem[] = [];
      if (
        'name' in body &&
        (!isString(body['name']) || body['name'].trim() === '' || body['name'].length > 200)
      )
        errors.push(['/name', 'invalid', 'Use 1 to 200 characters.']);
      checkZone(errors, body['timezone']);
      checkHosts(errors, body['hosts']);
      checkNetworks(errors, body['internal_networks']);
      if (errors.length > 0) return invalid(errors);
      if (hostTaken(body['hosts'], found.slug)) return hostConflict();
      if (isString(body['name'])) found.name = body['name'].trim();
      if (isString(body['timezone'])) found.timezone = body['timezone'];
      if ('cookie_domain' in body)
        found.cookie_domain = (body['cookie_domain'] as string | null) ?? null;
      if (Array.isArray(body['hosts']))
        found.hosts = (body['hosts'] as AnalyticsProperty['hosts']).map((h) => ({
          host: h.host,
          environment: h.environment ?? 'production',
        }));
      if (Array.isArray(body['internal_networks']))
        found.internal_networks = body['internal_networks'] as string[];
      touch(found);
      return HttpResponse.json(found, { headers: etag(found.version) });
    },
  ),
  http.post<{ slug: string }>(
    '/api/v1/analytics/properties/:slug\\:rotateBrowserKey',
    async ({ request, params }) => {
      const auth = adminGuard(request, true);
      if (auth instanceof Response) return auth;
      await log(request);
      const found = adminProp(params.slug);
      if (!found) return notFound();
      const now = new Date();
      const expires = new Date(now.getTime() + 24 * 3600 * 1000).toISOString();
      found.browser_keys = [
        { key: key('bk', found.slug), created_at: now.toISOString(), expires_at: null },
        ...found.browser_keys
          .filter((k) => k.expires_at == null)
          .map((k) => ({ ...k, expires_at: expires })),
      ];
      touch(found);
      return HttpResponse.json(found, { headers: etag(found.version) });
    },
  ),
  http.post<{ slug: string }>(
    '/api/v1/analytics/properties/:slug/write-keys',
    async ({ request, params }) => {
      const auth = adminGuard(request, true);
      if (auth instanceof Response) return auth;
      await log(request);
      const found = adminProp(params.slug);
      if (!found) return notFound();
      const body = await jsonBody(request.clone());
      if (body instanceof Response) return body;
      const label = body['label'];
      if (!isString(label) || label.trim() === '' || label.length > 200)
        return invalid([['/label', 'invalid', 'Use 1 to 200 characters.']]);
      const now = new Date().toISOString();
      const made = { id: nextId(), label: label.trim(), created_at: now, revoked_at: null };
      found.write_keys.push(made);
      return HttpResponse.json({ ...made, secret: key('wk', found.slug) }, { status: 201 });
    },
  ),
  http.post<{ slug: string; id: string }>(
    '/api/v1/analytics/properties/:slug/write-keys/:id\\:revoke',
    async ({ request, params }) => {
      const auth = adminGuard(request, true);
      if (auth instanceof Response) return auth;
      await log(request);
      const found = adminProp(params.slug);
      const wk = found?.write_keys.find((k) => k.id === params.id);
      if (!found || !wk) return notFound();
      wk.revoked_at ??= new Date().toISOString();
      return HttpResponse.json(found, { headers: etag(found.version) });
    },
  ),
  http.post<{ slug: string }>(
    '/api/v1/analytics/properties/:slug/consent-policies',
    async ({ request, params }) => {
      const auth = adminGuard(request, true);
      if (auth instanceof Response) return auth;
      await log(request);
      const found = adminProp(params.slug);
      if (!found) return notFound();
      const body = await jsonBody(request.clone());
      if (body instanceof Response) return body;
      const errors: FieldProblem[] = [];
      const mode = body['default_mode'];
      if (mode !== undefined && mode !== null && !CONSENT_MODES.includes(mode as ConsentMode))
        errors.push(['/default_mode', 'invalid', 'Choose a mode.']);
      const modes = object(body['modes']) ? body['modes'] : {};
      for (const [region, m] of Object.entries(modes)) {
        if (!REGION.test(region) || region === 'XX')
          errors.push([`/modes/${region}`, 'unknown_region', `${region} is not a known region.`]);
        else if (!CONSENT_MODES.includes(m as ConsentMode))
          errors.push([`/modes/${region}`, 'invalid', 'Choose a mode.']);
      }
      if (errors.length > 0) return invalid(errors);
      const policy = {
        version: found.consent_policy.version + 1,
        created_at: new Date().toISOString(),
        default_mode: (mode as ConsentMode | undefined) ?? found.consent_policy.default_mode,
        modes: modes as Record<string, ConsentMode>,
      };
      found.consent_policy = policy;
      syncSummary(found);
      return HttpResponse.json(policy, { status: 201 });
    },
  ),
  // ---- channel rules (web) ----
  http.get<{ property: string }>(
    '/api/v1/web/properties/:property/channel-rules',
    ({ request, params }) => {
      const auth = guard(request, false);
      if (auth instanceof Response) return auth;
      const active = mockWeb.rules.get(params.property)?.find((v) => v.active);
      if (!active) return notFound();
      return HttpResponse.json(plainRules(active), { headers: etag(active.version) });
    },
  ),
  http.get<{ property: string }>(
    '/api/v1/web/properties/:property/channel-rules/versions',
    ({ request, params }) => {
      const auth = guard(request, false);
      if (auth instanceof Response) return auth;
      const all = mockWeb.rules.get(params.property);
      return all ? HttpResponse.json({ items: all }) : notFound();
    },
  ),
  http.post<{ property: string }>(
    '/api/v1/web/properties/:property/channel-rules/versions',
    async ({ request, params }) => {
      const auth = adminGuard(request, true);
      if (auth instanceof Response) return auth;
      await log(request);
      const all = mockWeb.rules.get(params.property);
      const active = all?.find((v) => v.active);
      if (!all || !active) return notFound();
      const body = await jsonBody(request.clone());
      if (body instanceof Response) return body;
      const expected = expectedVersion(request);
      if (expected instanceof Response) return expected;
      if (expected === undefined) return problem(428, 'precondition_required', 'Send If-Match');
      if (expected !== active.version) return versionConflict(active);
      const errors: FieldProblem[] = [];
      const rules = checkRuleSet(errors, body['rules']);
      if (!rules || errors.length > 0) return invalid(errors);
      for (const v of all) v.active = false;
      const made: ChannelRuleVersion = {
        version: Math.max(...all.map((v) => v.version)) + 1,
        is_default: false,
        active: true,
        rules,
        created_at: new Date().toISOString(),
        created_by: MAYA,
      };
      all.unshift(made);
      return HttpResponse.json(plainRules(made), { status: 201, headers: etag(made.version) });
    },
  ),
  // ---- session rebuilds (web) ----
  http.get<{ property: string }>(
    '/api/v1/web/properties/:property/session-rebuilds',
    ({ request, params }) => {
      const auth = guard(request, false);
      if (auth instanceof Response) return auth;
      if (!hasProperty(params.property)) return notFound();
      return HttpResponse.json({ items: mockWeb.rebuilds.get(params.property) ?? [] });
    },
  ),
  http.post<{ property: string }>(
    '/api/v1/web/properties/:property/session-rebuilds',
    async ({ request, params }) => {
      const auth = adminGuard(request, true);
      if (auth instanceof Response) return auth;
      await log(request);
      if (!hasProperty(params.property)) return notFound();
      const body = await jsonBody(request.clone());
      if (body instanceof Response) return body;
      const { from, to } = body;
      const errors: FieldProblem[] = [];
      const date = /^\d{4}-\d{2}-\d{2}$/;
      if (!isString(from) || !date.test(from)) errors.push(['/from', 'invalid', 'Use YYYY-MM-DD.']);
      if (!isString(to) || !date.test(to)) errors.push(['/to', 'invalid', 'Use YYYY-MM-DD.']);
      if (errors.length === 0 && isString(from) && isString(to)) {
        if (from > to) errors.push(['/from', 'invalid', 'The first day is after the last day.']);
        if (to > new Date().toISOString().slice(0, 10))
          errors.push(['/to', 'invalid', 'The last day is after today.']);
        if (from < '2024-01-01') errors.push(['/from', 'too_old', 'No older than 25 months.']);
      }
      if (errors.length > 0) return invalid(errors);
      const list = mockWeb.rebuilds.get(params.property) ?? [];
      if (list.some((r) => r.status === 'queued' || r.status === 'running'))
        return problem(409, 'conflict', 'Conflict', {
          reason: 'rebuild_in_progress',
          detail: 'A rebuild is already queued or running.',
        });
      const days = Math.round((Date.parse(String(to)) - Date.parse(String(from))) / 86_400_000) + 1;
      const made: SessionRebuild = {
        id: nextId(),
        from: String(from),
        to: String(to),
        status: 'queued',
        days_done: 0,
        days_total: days,
        created_at: new Date().toISOString(),
        created_by: roleOf(auth) === 'admin' ? auth.user.user.id : MAYA,
      };
      mockWeb.rebuilds.set(params.property, [made, ...list].slice(0, 20));
      return HttpResponse.json(made, { status: 202 });
    },
  ),
];

/** The Overview the mock answers for `url` (tests edit it). A bad request throws its problems. */
export function overviewFor(url: URL, property = 'acme-site'): Overview {
  const built = buildOverview(url, property, !mockWeb.noData.has(property));
  if (Array.isArray(built)) throw new Error(built.map(([, , m]) => m).join('; '));
  return built;
}

/** The Events tab of a property: seen events and virtual events merged, then the goals. */
export function eventsTabFor(property: string): EventsTab {
  const virtual: EventsTabEvent[] = mockWeb.events
    .filter((e) => mockWeb.owner.get(e.slug) === property && e.archived_at == null)
    .map((e) => {
      const count = mockWeb.virtualCounts.get(e.slug) ?? 0;
      return {
        name: e.slug,
        title: e.name,
        kind: 'virtual',
        description: e.description,
        match: { event: e.event, rules: e.rules },
        count_7d: count,
        first_seen: count > 0 ? SEEN_AT : null,
        last_seen: count > 0 ? SEEN_AT : null,
        goals: [],
      };
    });
  const seen: EventsTabEvent[] = mockWeb.seen.map((e) => ({
    ...e,
    title: e.name,
    match: null,
    first_seen: SEEN_AT,
  }));
  const goals = mockWeb.goals
    .filter((g) => mockWeb.owner.get(g.slug) === property && g.archived_at == null)
    .sort((a, b) => a.name.localeCompare(b.name))
    .map((g) => ({
      slug: g.slug,
      name: g.name,
      kind: g.kind,
      match: g.matches,
      sessions_7d: mockWeb.sessions.get(g.slug) ?? 0,
      metrics: mockWeb.metrics.get(g.slug) ?? [],
    }));
  return {
    property,
    events: [...seen, ...virtual].sort((a, b) => b.count_7d - a.count_7d),
    goals,
  };
}

const reportHandlers: HttpHandler[] = [
  http.get<{ property: string }>(
    '/api/v1/web/properties/:property/events',
    ({ request, params }) => {
      const auth = guard(request, false);
      if (auth instanceof Response) return auth;
      if (!mockWeb.properties.some((p) => p.slug === params.property)) return notFound();
      return HttpResponse.json(eventsTabFor(params.property));
    },
  ),
  http.get<{ property: string }>(
    '/api/v1/web/properties/:property/overview',
    ({ request, params }) => {
      const auth = guard(request, false);
      if (auth instanceof Response) return auth;
      if (!mockWeb.properties.some((p) => p.slug === params.property)) return notFound();
      const built = buildOverview(
        new URL(request.url),
        params.property,
        !mockWeb.noData.has(params.property),
      );
      return Array.isArray(built) ? invalid(built) : HttpResponse.json(built);
    },
  ),
  http.get<{ property: string }>('/api/v1/web/properties/:property/live', ({ request, params }) => {
    const auth = guard(request, false);
    if (auth instanceof Response) return auth;
    if (!mockWeb.properties.some((p) => p.slug === params.property)) return notFound();
    const after = Number(new URL(request.url).searchParams.get('after') ?? 0);
    const from = Number.isInteger(after) && after > 0 ? after : 0;
    return HttpResponse.json({
      property: params.property,
      now: mockWeb.live.now,
      top_page: mockWeb.live.top === null ? null : { ...mockWeb.live.top },
      events: mockWeb.feed.slice(from).reverse(),
      cursor: String(mockWeb.feed.length),
      freshness: new Date().toISOString(),
    });
  }),
];

export const webHandlers: HttpHandler[] = [
  ...adminHandlers,
  http.get('/api/v1/web/properties', ({ request }) => {
    const auth = guard(request, false);
    if (auth instanceof Response) return auth;
    const { properties, countrySource } = mockWeb;
    return HttpResponse.json({
      items: properties,
      ...(countrySource === undefined ? {} : { country_source: countrySource }),
    });
  }),
  http.get<{ property: string }>('/api/v1/web/properties/:property', ({ request, params }) => {
    const auth = guard(request, false);
    if (auth instanceof Response) return auth;
    const found = mockWeb.properties.find((p) => p.slug === params.property);
    return found ? HttpResponse.json(found) : notFound();
  }),
  ...goalHandlers,
  ...eventHandlers,
  ...reportHandlers,
  ...companyHandlers(
    (slug) => mockWeb.properties.some((p) => p.slug === slug),
    (slug) => !mockWeb.noData.has(slug),
  ),
];
