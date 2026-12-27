/**
 * Test helpers of the setup page: an API that answers by `METHOD path`, fictional fixtures for
 * the server's steps, instance and checklist, and the test route tree with an admin whose setup
 * is pending. Not part of the app.
 */
import { createStubApi, type PlatformApi } from '@/data/api';
import type { Role } from '@/shell/sdk';
import type { ShellServices } from '@/shell/services';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';
import {
  checklistView,
  demoStatus,
  instanceView,
  pluginView,
  projectList,
  projectView,
  providerView,
  serverSteps,
  signupPolicy,
  stepRow,
} from './fixtures';
import { createSetupGate } from './state';

export {
  checklistView,
  demoStatus,
  instanceView,
  pluginView,
  projectList,
  projectView,
  providerView,
  serverSteps,
  signupPolicy,
  stepRow,
};

/** What a fake endpoint answers: data, an error status with a problem code, or nothing yet. */
export type FakeAnswer =
  { data: unknown } | { status: number; code?: string; extension?: object } | { pending: true };
export type FakeRoutes = Partial<Record<string, FakeAnswer | ((call: FakeCall) => FakeAnswer)>>;

export interface FakeCall {
  /** `METHOD /api/v1/path/{template}`. */
  key: string;
  body: unknown;
  pathParams: Record<string, string> | undefined;
  ifMatch: string | undefined;
  /** The query string values, as sent. */
  query: Record<string, string | number | undefined> | undefined;
}

interface FakeOptions {
  body?: unknown;
  pathParams?: Record<string, string> | undefined;
  ifMatch?: string | undefined;
  query?: Record<string, string | number | undefined> | undefined;
}

/**
 * An API for the setup page's tests: `request` answers by `METHOD path` (the path template, not the
 * filled path) and any route without an entry answers 404. `calls` records what was sent.
 */
export function fakeSetupApi(routes: FakeRoutes): { api: PlatformApi; calls: FakeCall[] } {
  const calls: FakeCall[] = [];
  const request = (method: string, path: string, options?: FakeOptions) => {
    const key = `${method} ${path}`;
    const call: FakeCall = {
      key,
      body: options?.body,
      pathParams: options?.pathParams,
      ifMatch: options?.ifMatch,
      query: options?.query,
    };
    calls.push(call);
    const route = routes[key];
    const answer = typeof route === 'function' ? route(call) : route;
    if (answer === undefined) {
      return Promise.resolve({
        error: { type: 'x', title: 'Not found', status: 404, code: 'not_found' },
        response: new Response(null, { status: 404 }),
      });
    }
    if ('pending' in answer) return new Promise<never>(() => undefined);
    if ('data' in answer) return Promise.resolve({ data: answer.data, response: new Response() });
    return Promise.resolve({
      error: {
        type: 'x',
        title: 'Error',
        status: answer.status,
        code: answer.code ?? 'error',
        ...answer.extension,
      },
      response: new Response(null, { status: answer.status }),
    });
  };
  return { api: createStubApi({ request: request as never }), calls };
}

/** What a pending Wrapt answers at first; a test overrides the routes it cares about. */
export function setupRoutes(over: FakeRoutes = {}): FakeRoutes {
  return {
    'GET /api/v1/admin/instance/steps': { data: { items: serverSteps() } },
    'GET /api/v1/admin/instance': { data: instanceView() },
    'GET /api/v1/projects': { data: projectList() },
    'GET /api/v1/projects/{slug}/resources': { data: { items: [] } },
    'PATCH /api/v1/projects/{slug}': { data: projectView({ name: 'Northwind', version: 3 }) },
    'GET /api/v1/threads/pool/buckets': { data: [] },
    'GET /api/v1/threads/repos/available': {
      data: { source: 'allow_list', items: [], next_cursor: null },
    },
    'GET /api/v1/integrations/catalog': { data: [] },
    'GET /api/v1/admin/instance/environment': { data: { tools: {}, runners: [] } },
    'GET /api/v1/admin/ai-payer': { data: { choice: null, options: [] } },
    'GET /api/v1/admin/invites': { data: { items: [], next_cursor: null } },
    'GET /api/v1/admin/auth-providers': { data: { items: [providerView('password')] } },
    'GET /api/v1/admin/signup': { data: signupPolicy() },
    'GET /api/v1/plugins': { data: { items: [] } },
    'GET /api/v1/admin/demo': { data: demoStatus() },
    'POST /api/v1/admin/demo:apply': { data: demoStatus({ tasks: 4, notes: 2 }) },
    'POST /api/v1/admin/instance/steps/{id}:complete': { data: stepRow('instance', 2) },
    'POST /api/v1/admin/instance/setup:complete': {
      data: instanceView({ setup_state: 'complete' }),
    },
    ...over,
  };
}

export interface RenderSetupOptions {
  routes?: FakeRoutes;
  role?: Role;
  /** Whether `bootstrap.setup_pending` is set (default true). */
  pending?: boolean;
  url?: string;
}

/** Renders the test route tree at `url` (default `/setup`) with the fake API behind the shell. */
export async function renderSetup({
  routes = {},
  role = 'admin',
  pending = true,
  url = '/setup',
}: RenderSetupOptions = {}) {
  const { api, calls } = fakeSetupApi(setupRoutes(routes));
  const services: ShellServices = {
    ...createFixtureServices({ role, api }),
    setup: createSetupGate(pending),
  };
  const rendered = await renderApp(url, { services });
  return { ...rendered, calls, services };
}
