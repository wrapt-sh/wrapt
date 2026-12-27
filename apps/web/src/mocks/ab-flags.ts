import { http, HttpResponse, type HttpHandler } from 'msw';
import type { Flag, FlagChange } from './ab-types';
import type { MockAb } from './ab';
import {
  authenticate,
  authenticateUnsafe,
  etag,
  expectedVersion,
  jsonBody,
  listParams,
  object,
  problem,
  versionConflict,
} from './http';
import { isMockReviewer } from './ab-reviewers';
import { findMockUser } from './fixtures';

/*
 * The flags of `/api/v1/ab/flags*` for `pnpm dev:mock` and the tests (DT10b B6): the list, one
 * flag (by `FF-n` or slug), its audit trail, the rules of an environment, the kill switch and
 * archive. They mirror the server's rules the screen depends on: the kill switch and restore are
 * for reviewers and admins, archive for the owner and admins and not while a running test uses
 * the flag, a kill needs a reason, a rule's value is of the flag's type, experiment rules are kept
 * after the hand-written ones. Every write is kept in `mockAb.writes`.
 */

/** A flag with its audit trail (newest first). */
export interface MockFlag {
  flag: Flag;
  changes: FlagChange[];
}

const MAYA = '0192f3a0-0000-7000-8000-000000000001';
const TOM = '0192f3a0-0000-7000-8000-000000000002';
const T0 = '2026-09-01T08:00:00Z';
const ENVIRONMENTS = ['production', 'staging', 'development'] as const;
const id = (n: number): string => `0192f3a0-0000-7000-8000-0000000c${String(n).padStart(4, '0')}`;
const nowIso = (): string => new Date().toISOString();

type Rule = Flag['environments'][number]['rules'][number];

function make(
  n: number,
  slug: string,
  description: string,
  type: Flag['flag_type'],
  defaultValue: unknown,
  rules: Partial<Record<(typeof ENVIRONMENTS)[number], Rule[]>>,
  extra: Partial<Flag> = {},
): MockFlag {
  const key = `FF-${String(n)}`;
  return {
    flag: {
      browser_visible: true,
      created_at: T0,
      default_value: defaultValue,
      description,
      environments: ENVIRONMENTS.map((environment) => ({
        environment,
        killed: false,
        rules: rules[environment] ?? [],
      })),
      experiments: [],
      flag_type: type,
      id: id(n),
      key,
      killed: false,
      last_changed_at: '2026-10-12T09:00:00Z',
      number: n,
      owner_id: MAYA,
      slug,
      state: 'active',
      updated_at: '2026-10-12T09:00:00Z',
      url: `/ab/flags/${key}`,
      version: 1,
      ...extra,
    },
    changes: [
      {
        at: '2026-10-12T09:00:00Z',
        changed_by: MAYA,
        id: id(n * 100 + 1),
        reason: 'Rollout started',
        environment: 'staging',
        before: { rules: [] },
        after: { rules: rules.staging ?? [] },
      },
      {
        at: T0,
        changed_by: MAYA,
        id: id(n * 100),
        before: null,
        after: { state: 'active', default_value: defaultValue },
      },
    ],
  };
}

/** Fictional flags: one served by a running test, one rolling out, one idle, one archived. */
export function initialFlags(): MockFlag[] {
  return [
    make(
      2,
      'checkout-wallets',
      'Wallet buttons on the checkout',
      'boolean',
      false,
      {},
      { state: 'archived', archived_at: '2026-10-01T10:00:00Z' },
    ),
    make(
      3,
      'pricing-annual-default',
      'Annual billing first on /pricing',
      'boolean',
      false,
      {
        production: [{ id: 'r-ab14', kind: 'experiment', experiment: 'AB-14' }],
        staging: [{ id: 'r-s1', kind: 'force', value: true }],
      },
      { experiments: ['AB-14'] },
    ),
    make(
      4,
      'onboarding-reports-first',
      'Show the reports before connecting a repo',
      'boolean',
      false,
      {},
    ),
    make(
      5,
      'trial-length',
      'Trial length in days for new workspaces',
      'number',
      14,
      { production: [{ id: 'r-t1', kind: 'rollout', value: 21, coverage: 0.5 }] },
      { owner_id: TOM },
    ),
  ];
}

const notFound = () => problem(404, 'not_found', 'Not found');
const invalid = (pointer: string, message: string) =>
  problem(422, 'validation_failed', message, { errors: [{ pointer, code: 'invalid', message }] });

const typeOk = (type: Flag['flag_type'], v: unknown): boolean =>
  type === 'boolean'
    ? typeof v === 'boolean'
    : type === 'string'
      ? typeof v === 'string'
      : type === 'number'
        ? typeof v === 'number' && Number.isFinite(v)
        : v !== undefined;

export function abFlagHandlers(mockAb: MockAb): HttpHandler[] {
  const find = (key: string): MockFlag | undefined =>
    mockAb.flags.find((f) => f.flag.key === key.toUpperCase() || f.flag.slug === key);

  const read = (): Response | undefined => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    return findMockUser(auth.user.user.id)?.role === 'guest' ? notFound() : undefined;
  };
  const one = (f: Flag) =>
    HttpResponse.json(f, { headers: { ...etag(f.version), 'Cache-Control': 'no-store' } });

  /** The shared frame of a write: auth, existence, body, `If-Match`, the log. */
  const act = async (
    request: Request,
    key: string,
    opts: { body: boolean; role: 'any' | 'reviewer' | 'owner' },
    run: (c: { m: MockFlag; body: Record<string, unknown>; userId: string }) => Response,
  ): Promise<Response> => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    const user = findMockUser(auth.user.user.id);
    if (user?.role === 'guest') return notFound();
    const m = find(key);
    if (!m) return notFound();
    let body: Record<string, unknown> = {};
    if (opts.body) {
      const parsed = await jsonBody(request.clone());
      if (parsed instanceof Response) return parsed;
      body = parsed;
    }
    mockAb.writes.push({
      method: request.method,
      path: new URL(request.url).pathname,
      body: opts.body ? body : undefined,
      ifMatch: request.headers.get('If-Match'),
    });
    const userId = auth.user.user.id;
    const admin = isMockReviewer(mockAb.reviewers, userId);
    if (opts.role === 'reviewer' && !admin)
      return problem(403, 'forbidden', 'Reviewers and admins only', {
        detail: 'Reviewers and admins only',
      });
    if (opts.role === 'owner' && !admin && m.flag.owner_id !== userId)
      return problem(403, 'forbidden', 'The owner, reviewers and admins only', {
        detail: 'The owner, reviewers and admins only',
      });
    const expected = expectedVersion(request);
    if (expected instanceof Response) return expected;
    if (expected !== undefined && expected !== m.flag.version) return versionConflict(m.flag);
    return run({ m, body, userId });
  };

  /** Records the change, moves the version and recomputes `killed`. */
  const commit = (
    m: MockFlag,
    userId: string,
    change: Pick<FlagChange, 'environment' | 'before' | 'after' | 'reason'>,
  ): void => {
    const at = nowIso();
    m.flag.version += 1;
    m.flag.updated_at = at;
    m.flag.last_changed_at = at;
    m.flag.killed = m.flag.environments.some((e) => e.killed);
    m.changes.unshift({ ...change, at, changed_by: userId, id: id(900 + m.changes.length) });
  };

  return [
    http.get('/api/v1/ab/flags', ({ request }) => {
      const refused = read();
      if (refused) return refused;
      const params = listParams(request, ['state', 'q', 'limit', 'cursor']);
      if (params instanceof Response) return params;
      if (mockAb.failing.includes('/api/v1/ab/flags'))
        return problem(500, 'internal', 'Something went wrong');
      const state = params.get('state');
      if (state !== null && state !== 'active' && state !== 'archived')
        return problem(422, 'invalid_query', 'The parameter `state` is active or archived.');
      const q = params.get('q')?.toLowerCase();
      const items = mockAb.flags
        .map((m) => m.flag)
        .filter((f) => (state ? f.state === state : true))
        .filter((f) => (q ? `${f.slug} ${f.description}`.toLowerCase().includes(q) : true))
        .sort((a, b) => b.number - a.number);
      return HttpResponse.json(
        { items, next_cursor: null },
        { headers: { 'Cache-Control': 'no-store' } },
      );
    }),

    http.get('/api/v1/ab/flags/:key/changes', ({ params }) => {
      const refused = read();
      if (refused) return refused;
      if (mockAb.failing.includes('/api/v1/ab/flags/{key}/changes'))
        return problem(500, 'internal', 'Something went wrong');
      const m = find(String(params['key']));
      return m
        ? HttpResponse.json(m.changes, { headers: { 'Cache-Control': 'no-store' } })
        : notFound();
    }),

    http.get('/api/v1/ab/flags/:key', ({ params }) => {
      const refused = read();
      if (refused) return refused;
      const m = find(String(params['key']));
      return m ? one(m.flag) : notFound();
    }),

    http.patch('/api/v1/ab/flags/:key/rules/:environment', ({ request, params }) =>
      act(request, String(params['key']), { body: true, role: 'any' }, ({ m, body, userId }) => {
        const env = m.flag.environments.find(
          (e) => e.environment === String(params['environment']),
        );
        if (!env) return notFound();
        if (m.flag.state === 'archived')
          return problem(409, 'invalid_state', 'The flag is archived.');
        if (!Array.isArray(body['rules'])) return invalid('/rules', 'Send the rules.');
        const written: Rule[] = [];
        for (const [i, raw] of (body['rules'] as unknown[]).entries()) {
          if (!object(raw)) return invalid(`/rules/${String(i)}`, 'A rule is an object.');
          const kind = raw['kind'];
          if (kind !== 'force' && kind !== 'rollout')
            return invalid(`/rules/${String(i)}/kind`, 'Hand-written rules are force or rollout.');
          if (!typeOk(m.flag.flag_type, raw['value']))
            return invalid(`/rules/${String(i)}/value`, `The value must be a ${m.flag.flag_type}.`);
          const coverage = raw['coverage'];
          if (kind === 'rollout') {
            if (typeof coverage !== 'number' || coverage < 0 || coverage > 1)
              return invalid(
                `/rules/${String(i)}/coverage`,
                'A rollout needs a share from 0 to 1.',
              );
          }
          written.push({
            id: `r-${String(m.flag.version)}-${String(i)}`,
            kind,
            value: raw['value'],
            ...(kind === 'rollout' ? { coverage: coverage as number } : {}),
            ...(raw['condition'] === undefined ? {} : { condition: raw['condition'] }),
          });
        }
        const before = env.rules;
        const kept = before.filter((r) => r.kind === 'experiment');
        const kill = before.filter((r) => r.id === 'kill');
        env.rules = [...kill, ...written, ...kept];
        const reason = typeof body['reason'] === 'string' ? body['reason'] : null;
        commit(m, userId, {
          environment: env.environment,
          before: { rules: before },
          after: { rules: env.rules },
          reason,
        });
        return one(m.flag);
      }),
    ),

    http.post('/api/v1/ab/flags/:key\\:kill', ({ request, params }) =>
      act(
        request,
        String(params['key']),
        { body: true, role: 'reviewer' },
        ({ m, body, userId }) => {
          const env = m.flag.environments.find((e) => e.environment === body['environment']);
          if (!env) return invalid('/environment', 'Choose an environment of the flag.');
          const reason = typeof body['reason'] === 'string' ? body['reason'].trim() : '';
          if (reason === '') return invalid('/reason', 'A kill needs a reason.');
          if (env.killed)
            return problem(409, 'invalid_state', 'The kill switch is already on there.');
          const value = body['value'] === undefined ? m.flag.default_value : body['value'];
          if (!typeOk(m.flag.flag_type, value))
            return invalid('/value', `The safe value must be a ${m.flag.flag_type}.`);
          const before = { killed: false, rules: env.rules };
          env.killed = true;
          env.kill_reason = reason;
          env.kill_value = value;
          env.killed_by = userId;
          env.killed_at = nowIso();
          env.rules = [{ id: 'kill', kind: 'force', value }, ...env.rules];
          // The bound running tests of that environment stop (reason `business`).
          for (const key of m.flag.experiments) {
            const f = mockAb.fixtures.find((x) => x.experiment.key === key);
            if (
              f &&
              f.experiment.status === 'running' &&
              f.experiment.environment === env.environment
            ) {
              f.experiment.status = 'stopped';
              f.experiment.version += 1;
            }
          }
          commit(m, userId, {
            environment: env.environment,
            before,
            after: { killed: true, kill_value: value, rules: env.rules },
            reason,
          });
          return one(m.flag);
        },
      ),
    ),

    http.post('/api/v1/ab/flags/:key\\:restore', ({ request, params }) =>
      act(
        request,
        String(params['key']),
        { body: true, role: 'reviewer' },
        ({ m, body, userId }) => {
          const env = m.flag.environments.find((e) => e.environment === body['environment']);
          if (!env) return invalid('/environment', 'Choose an environment of the flag.');
          if (!env.killed) return problem(409, 'invalid_state', 'The kill switch is not on there.');
          const before = { killed: true, rules: env.rules };
          env.killed = false;
          delete env.kill_reason;
          delete env.kill_value;
          delete env.killed_by;
          delete env.killed_at;
          env.rules = env.rules.filter((r) => r.id !== 'kill');
          commit(m, userId, {
            environment: env.environment,
            before,
            after: { killed: false, rules: env.rules },
            reason: null,
          });
          return one(m.flag);
        },
      ),
    ),

    http.post('/api/v1/ab/flags/:key\\:archive', ({ request, params }) =>
      act(request, String(params['key']), { body: false, role: 'owner' }, ({ m, userId }) => {
        if (m.flag.state === 'archived')
          return problem(409, 'invalid_state', 'The flag is already archived.');
        const running = m.flag.experiments.find(
          (key) =>
            mockAb.fixtures.find((x) => x.experiment.key === key)?.experiment.status === 'running',
        );
        if (running)
          return problem(
            409,
            'invalid_state',
            `${running} is running on this flag. Stop it first.`,
          );
        m.flag.state = 'archived';
        m.flag.archived_at = nowIso();
        commit(m, userId, {
          environment: null,
          before: { state: 'active' },
          after: { state: 'archived' },
          reason: null,
        });
        return one(m.flag);
      }),
    ),
  ];
}
