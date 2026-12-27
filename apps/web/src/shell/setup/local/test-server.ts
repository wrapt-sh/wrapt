/**
 * A fake local Wrapt for the tests of `/setup/local`, at the level of `fetch`: the requests go
 * through the app's real transport (`createAppApi`), so the headers it sends are the ones tested.
 * Like the server (ADR-0009 §Sessions), it refuses any write outside `/auth/` that does not carry
 * the session's `X-CSRF-Token`. Fictional data only. Not part of the app.
 */
import { createAppApi } from '@/data/api';
import { createSessionStore, type SessionStore } from '@/data/session';
import type { LocalRunnerStatus } from '../local-runner-types';

export const USER_ID = '0195f000-0000-7000-8000-00000000a11c';
export const CSRF = 'csrf-fake-token';

type Json = Record<string, unknown>;

/** One request the fake server saw. */
export interface SeenRequest {
  /** `METHOD /path`, with the filled path. */
  key: string;
  body: unknown;
  csrf: string | null;
}

/** A failure the server answers instead of the route, `times` times (default once). */
export interface ScriptedFailure {
  status: number;
  body?: Json;
  times?: number;
}

/** An installed module plugin: what it requires, and its state before the preset (`disabled`). */
export interface FakePlugin {
  id: string;
  requires?: string[];
  state?: string;
}

export interface FakeServerOptions {
  /** The installed module plugins and their state before the preset is applied. */
  plugins?: FakePlugin[];
  /** The plugin ids the `local` preset switches on. */
  presetPlugins?: string[];
  /**
   * The answers of `GET /admin/local-runner`, in turn (the last repeats); `null`: 404. Without it
   * the runner is available, and runs once enabled.
   */
  runner?: (LocalRunnerStatus | null)[];
  /** What `:check` finds for each provider (default `ok`). */
  check?: Partial<
    Record<
      'anthropic' | 'openai' | 'anthropic_api' | 'openai_api',
      { status: string; last_error?: string }
    >
  >;
  /** Failures by request key (`METHOD /path`). */
  fail?: Record<string, ScriptedFailure>;
  /** The preset the server recorded before this run; without it the first admin's. */
  preset?: string | null;
  /** The setup session of `/auth/setup/admin`; `expired` until a good code is exchanged. */
  setupSession?: 'live' | 'expired';
  /** An administrator exists already, made by somebody else or by a run before this one. */
  adminExists?: boolean;
  /** This browser is signed in already (a setup that was interrupted). */
  signedIn?: boolean;
  /** The people who already have an open invite. */
  invited?: string[];
  /** What `POST /admin/invites` answers for an address instead of `invited`. */
  outcomes?: Record<string, string>;
  /** More of `GET /auth/options`: a request from this computer (`local`), a sign-in provider. */
  authOptions?: Json;
  /** The session store the API reads (default: its own). A page uses the app's. */
  sessionStore?: SessionStore;
}

/** The one setup code the fake server takes. */
export const SETUP_CODE = 'wsetup_fictional-code';

export const runnerStatus = (over: Partial<LocalRunnerStatus> = {}): LocalRunnerStatus => ({
  available: true,
  reasons: [],
  enabled: false,
  state: 'off',
  last_error: null,
  profile: 'managed-local',
  ...over,
});

const MODULES = [
  'tasks',
  'notes',
  'boards',
  'meetings',
  'crm',
  'campaigns',
  'mail',
  'revenue',
  'web-analytics',
  'product-analytics',
  'ab-tests',
];

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': status >= 400 ? 'application/problem+json' : 'application/json' },
  });

const problem = (status: number, code: string, extra: Json = {}) =>
  json({ type: 'about:blank', title: code, status, code, ...extra }, status);

/** The fake server, its API (with its own session store) and what it saw. */
export function fakeLocalServer(options: FakeServerOptions = {}) {
  const seen: SeenRequest[] = [];
  const fail = new Map(
    Object.entries(options.fail ?? {}).map(([key, f]) => [key, { ...f, left: f.times ?? 1 }]),
  );
  const presetPlugins = new Set(options.presetPlugins ?? ['tasks', 'notes']);
  const state = {
    session: options.signedIn === true,
    owner: options.adminExists === true || options.signedIn === true,
    setupSession: options.setupSession ?? 'live',
    preset: options.preset === undefined ? 'local' : options.preset,
    name: 'Wrapt',
    payer: null as string | null,
    invited: [...(options.invited ?? [])],
    signup: 'invite',
    presetApplied: false,
    setupComplete: false,
    steps: new Map<string, string>([
      ['plugins', 'todo'],
      ['runner', 'todo'],
      ['ai', 'todo'],
    ]),
    plugins: new Map(
      (options.plugins ?? MODULES.map((id): FakePlugin => ({ id }))).map((p) => [
        p.id,
        { id: p.id, requires: p.requires ?? [], state: p.state ?? 'disabled' },
      ]),
    ),
    buckets: [] as Json[],
    runnerReads: 0,
    runnerEnabled: false,
  };
  const runnerAt = (): LocalRunnerStatus | null => {
    const list = options.runner;
    if (list === undefined) {
      return state.runnerEnabled
        ? runnerStatus({ enabled: true, state: 'running' })
        : runnerStatus();
    }
    const value = list[Math.min(state.runnerReads, list.length - 1)];
    return value === undefined ? null : value;
  };

  const pluginView = (p: { id: string; requires: string[]; state: string }) => ({
    id: p.id,
    name: p.id,
    version: '1.0.0',
    kind: 'module',
    state: p.state,
    requires: p.requires,
    core: false,
  });

  const route = (method: string, path: string, body: Json): Response => {
    const at = (re: RegExp) => re.exec(path);
    if (method === 'POST' && path === '/auth/setup/owner') {
      if (state.owner) return json({ error: 'admin_exists' }, 409);
      state.owner = true;
      state.session = true;
      return json({ redirect: '/setup' });
    }
    if (method === 'GET' && path === '/auth/options') {
      return json({
        instance_name: state.name,
        setup: 'pending',
        admin_exists: state.owner,
        password: true,
        providers: [],
        signup: 'invite',
        signup_email: false,
        mail: false,
        magic_link: false,
        ...options.authOptions,
      });
    }
    if (method === 'GET' && path === '/auth/setup/session') {
      return state.setupSession === 'live' ? json({}) : json({ error: 'invalid_or_expired' }, 400);
    }
    if (method === 'POST' && path === '/auth/setup/exchange') {
      if (state.owner || body['token'] !== SETUP_CODE) {
        return json({ error: 'invalid_or_expired' }, 400);
      }
      state.setupSession = 'live';
      return json({});
    }
    if (method === 'POST' && path === '/auth/setup/admin') {
      // As the server: creating the admin ends every setup session, so a second call is refused.
      if (state.owner || state.setupSession !== 'live') {
        return json({ error: 'invalid_or_expired' }, 400);
      }
      state.owner = true;
      state.session = body['provider'] !== true;
      state.preset = String(body['preset']);
      return json({ redirect: body['provider'] === true ? '/auth/login/start' : '/setup' });
    }
    if (!state.session) return problem(401, 'unauthenticated');
    if (method === 'GET' && path === '/api/v1/bootstrap') {
      return json({
        csrf_token: CSRF,
        user: { id: USER_ID, display_name: 'Owner' },
        role: 'admin',
        setup_pending: !state.setupComplete,
      });
    }
    if (method === 'GET' && path === '/api/v1/admin/instance') {
      return json({
        name: state.name,
        preset: state.preset,
        preset_applied: state.presetApplied,
        setup_state: state.setupComplete ? 'complete' : 'pending',
      });
    }
    if (method === 'GET' && path === '/api/v1/admin/instance/presets') {
      return json({
        items: [
          { id: 'local', sign_up: 'closed' },
          { id: 'personal', sign_up: 'closed' },
          { id: 'company', sign_up: 'invite' },
        ],
      });
    }
    if (method === 'GET' && path === '/api/v1/admin/signup') {
      return json({ mode: state.signup, revision: 4 });
    }
    if (method === 'PATCH' && path === '/api/v1/admin/signup') {
      state.signup = String(body['mode']);
      return json({ mode: state.signup, revision: 5 });
    }
    if (path === '/api/v1/admin/settings/system.instance_name') {
      if (method === 'PATCH') state.name = (body['value'] as { name: string }).name;
      return json({ key: 'system.instance_name', value: { name: state.name }, revision: 1 });
    }
    if (path === '/api/v1/admin/ai-payer') {
      if (method === 'PATCH') {
        if (
          body['choice'] === 'company_account' &&
          !state.buckets.some((b) => b['sharing'] === 'org_seat')
        ) {
          return problem(409, 'no_organization_seat');
        }
        state.payer = String(body['choice']);
      }
      return json({ choice: state.payer, options: [] });
    }
    if (method === 'GET' && path === '/api/v1/admin/invites') {
      return json({
        items: state.invited.map((email) => ({ email, state: 'pending' })),
        next_cursor: null,
        email_enabled: false,
      });
    }
    if (method === 'POST' && path === '/api/v1/admin/invites') {
      if (state.payer === null) return problem(409, 'first_invite_checklist_incomplete');
      const emails = body['emails'] as string[];
      const results = emails.map((email) => {
        const outcome = options.outcomes?.[email] ?? 'invited';
        if (outcome === 'invited') state.invited.push(email);
        return {
          email,
          outcome,
          link: outcome === 'invited' ? `https://wrapt.example/invite#hrn_inv_${email}` : null,
        };
      });
      return json({ email_enabled: false, results });
    }
    const complete = at(/^\/api\/v1\/admin\/instance\/steps\/([a-z_]+):complete$/);
    if (method === 'POST' && complete?.[1] !== undefined) {
      state.steps.set(complete[1], 'done');
      return json({ id: complete[1], state: 'done' });
    }
    if (method === 'POST' && at(/^\/api\/v1\/admin\/instance\/presets\/[a-z]+:apply$/)) {
      state.presetApplied = true;
      for (const p of state.plugins.values()) {
        if (presetPlugins.has(p.id)) p.state = 'enabled';
      }
      return json({ plugins: [] });
    }
    if (method === 'GET' && path === '/api/v1/plugins') {
      return json({ items: [...state.plugins.values()].map(pluginView) });
    }
    const plugin = at(/^\/api\/v1\/plugins\/([a-z-]+):(enable|disable)$/);
    if (method === 'POST' && plugin?.[1] !== undefined) {
      const found = state.plugins.get(plugin[1]);
      if (found === undefined) return problem(404, 'not_found');
      if (plugin[2] === 'enable') {
        // As the server does: a requirement that is off refuses the plain call, and a body's
        // `with_requirements` must name exactly the requirements that are off (closure, in order).
        const missing: string[] = [];
        const visit = (id: string, seen: Set<string>) => {
          if (seen.has(id)) return;
          seen.add(id);
          const required = state.plugins.get(id);
          if (required === undefined) return;
          for (const r of required.requires) visit(r, seen);
          if (required.state !== 'enabled') missing.push(id);
        };
        const seen = new Set([found.id]);
        for (const r of found.requires) visit(r, seen);
        const named = body['with_requirements'];
        if (named === undefined && missing.length > 0) {
          return problem(409, 'plugin_requires_disabled', { plugins: missing });
        }
        if (
          named !== undefined &&
          [...(named as string[])].sort().join() !== [...missing].sort().join()
        ) {
          return problem(409, 'plugin_requirements_changed', { plugins: missing });
        }
        for (const id of missing) {
          const required = state.plugins.get(id);
          if (required !== undefined) required.state = 'enabled';
        }
      }
      found.state = plugin[2] === 'enable' ? 'enabled' : 'disabled';
      return json(pluginView(found));
    }
    if (method === 'GET' && path === '/api/v1/admin/local-runner') {
      const runner = runnerAt();
      state.runnerReads += 1;
      return runner === null ? problem(404, 'not_found') : json(runner);
    }
    if (method === 'POST' && path === '/api/v1/admin/local-runner:enable') {
      if (body['acknowledge'] !== true) {
        return problem(409, 'conflict', { reason: 'acknowledgement_required' });
      }
      state.runnerEnabled = true;
      return json(runnerStatus({ enabled: true, state: 'starting' }));
    }
    if (method === 'POST' && path === '/api/v1/admin/local-runner:disable') {
      state.runnerEnabled = false;
      return json(runnerStatus({ enabled: false, state: 'off' }));
    }
    if (method === 'GET' && path === '/api/v1/threads/pool/buckets') return json(state.buckets);
    if (method === 'POST' && path === '/api/v1/threads/pool/buckets') {
      const bucket = {
        id: `0195f000-0000-7000-8000-0000000000b${String(state.buckets.length + 1)}`,
        provider: body['provider'],
        sharing: body['sharing'],
        holder_id: body['holder_id'],
        status: 'ok',
        credential: null,
        last_error: null,
      };
      state.buckets.push(bucket);
      return json(bucket, 201);
    }
    const bucket = at(/^\/api\/v1\/threads\/pool\/buckets\/([0-9a-f-]+)(\/credential|:check)$/);
    if (method === 'POST' && bucket?.[1] !== undefined) {
      const found = state.buckets.find((b) => b['id'] === bucket[1]);
      if (found === undefined) return problem(404, 'not_found');
      if (bucket[2] === '/credential') {
        found['credential'] = { credential_type: body['credential_type'], fingerprint: 'fake' };
        return json(found);
      }
      const provider = found['provider'] as keyof NonNullable<FakeServerOptions['check']>;
      const outcome = options.check?.[provider] ?? { status: 'ok' };
      found['status'] = outcome.status;
      found['last_error'] = outcome.last_error ?? null;
      return json(found);
    }
    if (method === 'GET' && path === '/api/v1/admin/instance/steps') {
      return json({
        items: [...state.steps].map(([id, s], order) => ({
          id,
          order,
          title: id,
          description: '',
          required: false,
          state: s,
        })),
      });
    }
    if (method === 'POST' && path === '/api/v1/admin/instance/setup:complete') {
      state.setupComplete = true;
      return json({ setup_state: 'complete' });
    }
    return problem(404, 'not_found');
  };

  const fetch = async (input: RequestInfo | URL): Promise<Response> => {
    const request = input instanceof Request ? input : new Request(input);
    const url = new URL(request.url);
    const path = decodeURIComponent(url.pathname);
    const key = `${request.method} ${path}`;
    const text = await request.text();
    const body = text === '' ? {} : (JSON.parse(text) as Json);
    const csrf = request.headers.get('X-CSRF-Token');
    seen.push({ key, body: text === '' ? undefined : body, csrf });
    const write = request.method !== 'GET' && request.method !== 'HEAD';
    if (write && !path.startsWith('/auth/') && csrf !== CSRF) {
      return problem(403, 'csrf_failed');
    }
    const failure = fail.get(key);
    if (failure !== undefined && failure.left > 0) {
      failure.left -= 1;
      return failure.status >= 400 && failure.body === undefined
        ? problem(failure.status, 'error')
        : json(failure.body ?? {}, failure.status);
    }
    return route(request.method, path, body);
  };

  const session = options.sessionStore ?? createSessionStore();
  const api = createAppApi({ release: 'test', fetch, session });
  return { api, session, seen, state };
}
