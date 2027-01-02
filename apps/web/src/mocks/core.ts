import { parseRef } from '@wrapt/api-client/refs';
import { getResponse, http, HttpResponse, type HttpHandler } from 'msw';
import { FIRST_PARTY_PLUGINS } from '@/shell/plugins/first-party.gen';
import { problem } from './http';
import { counterHandlers, isMockInstalled, mockInstalled } from './installed';

/**
 * The mock server of a Wrapt without plugins, for `pnpm dev:mock:core`, the tests of the core and
 * its pictures: the mock world of the other handlers without everything that belongs to a plugin.
 */

/** The first segment after `/api/v1` of what a plugin serves. */
const PLUGIN_AREAS: ReadonlySet<string> = new Set([
  'ab',
  'analytics',
  'board-folders',
  'board-templates',
  'boards',
  'campaigns',
  'companies',
  'crm',
  'deals',
  'directory',
  'meetings',
  'notes',
  'outreach',
  'people',
  'product',
  'revenue',
  'tasks',
  'web',
]);

const PREFIXES: ReadonlySet<string> = new Set(FIRST_PARTY_PLUGINS.flatMap((p) => p.prefixes));

/** Whether a word of `list` is of a plugin that is not here. */
const isAway = (list: ReadonlySet<string>, word: string): boolean =>
  list.has(word) && !isMockInstalled(word.startsWith('board-') ? 'boards' : word);

/** Whether `ref` names an entity of a plugin (`T-205`). */
export function isPluginRef(ref: string): boolean {
  const parsed = parseRef(ref);
  return parsed.ok && parsed.value.type === 'key' && isAway(PREFIXES, parsed.value.prefix);
}

/** Keys whose value is the id of a module or a plugin. */
const ID_KEYS: ReadonlySet<string> = new Set([
  'id',
  'module',
  'plugin',
  'plugin_id',
  'owner',
  'data_class',
]);
const PLUGIN_IDS: ReadonlySet<string> = new Set([
  ...PLUGIN_AREAS,
  ...FIRST_PARTY_PLUGINS.flatMap((p) => [p.id, ...p.dataClasses]),
]);

/** Whether a text names something of a plugin: an entity (`T-205`), a kind or a scope (`crm.pii`). */
function namesPlugin(text: string): boolean {
  const [, area] = /^(?:dc:)?([a-z-]+)[.:][a-z_.]+$/.exec(text) ?? [];
  if (area !== undefined && isAway(PLUGIN_AREAS, area)) return true;
  return (text.match(/\b[A-Z]{1,3}-\d+\b/g) ?? []).some(isPluginRef);
}

/** Whether an entry of a list is about a plugin, by its own fields. Its lists do not count. */
export function ofPlugin(entry: unknown): boolean {
  if (typeof entry === 'string') return isAway(PLUGIN_IDS, entry) || namesPlugin(entry);
  if (typeof entry !== 'object' || entry === null || Array.isArray(entry)) return false;
  return Object.entries(entry).some(([key, value]) =>
    typeof value === 'string'
      ? namesPlugin(value) || (ID_KEYS.has(key) && isAway(PLUGIN_IDS, value))
      : ofPlugin(value),
  );
}

/** The connections and onboarding steps that only plugins use. */
const PLUGIN_CONNECTORS: ReadonlySet<unknown> = new Set(['granola', 'google', 'stripe', 'email']);

function ofPluginConnector(entry: unknown): boolean {
  if (typeof entry !== 'object' || entry === null) return false;
  const { id, provider } = entry as { id?: unknown; provider?: unknown };
  return PLUGIN_CONNECTORS.has(provider ?? id);
}

/** An answer whose lists, at any depth, have no entry that `drop` takes out. */
function without(body: unknown, drop: (entry: unknown) => boolean): unknown {
  if (Array.isArray(body))
    return body.filter((entry) => !drop(entry)).map((entry) => without(entry, drop));
  if (typeof body !== 'object' || body === null) return body;
  return Object.fromEntries(
    Object.entries(body).map(([key, value]) => [key, without(value, drop)]),
  );
}

/** `all`, with the paths of plugins answered as the server does and their entries left out. */
export function coreHandlers(all: HttpHandler[]): HttpHandler[] {
  return [
    http.all('/api/v1/*', async ({ request }) => {
      const area = new URL(request.url).pathname.split('/')[3] ?? '';
      if (isAway(PLUGIN_AREAS, area))
        return problem(404, 'not_found', 'Not found', {
          module_code: 'plugin_unavailable',
        } as Parameters<typeof problem>[3]);
      if (request.method !== 'GET') return undefined;
      // The handlers name paths without a host, and outside a page nothing else says which it is.
      const baseUrl = new URL(request.url).origin;
      const response = await getResponse(all, request.clone(), { baseUrl });
      if (response?.status !== 200) return response;
      if (response.headers.get('Content-Type')?.includes('json') !== true) return response;
      const connectors = /\/(integrations|onboarding)\b/.test(new URL(request.url).pathname);
      const body = without(
        await response.json(),
        connectors ? (entry) => ofPlugin(entry) || ofPluginConnector(entry) : ofPlugin,
      ) as Record<string, unknown> | unknown[];
      if (area === 'bootstrap') {
        // A plugin without a `web` part has its screens in this build, as a module like any other.
        const { modules, features } = body as unknown as { modules: string[]; features: string[] };
        const inBuild = mockInstalled().filter((p) => !p.web && !modules.includes(p.id));
        Object.assign(body, {
          plugins: mockInstalled(),
          features: [...new Set([...features, ...mockInstalled().map((p) => `${p.id}.enabled`)])],
          modules: [...modules, ...inBuild.map((p) => p.id)],
        });
      }
      const headers = new Headers(response.headers);
      headers.delete('Content-Length');
      return HttpResponse.json(body, { headers });
    }),
    ...counterHandlers,
    ...all,
  ];
}
