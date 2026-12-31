import type { InstalledPluginWeb } from '@wrapt/plugin-web-sdk/host';
import { http, HttpResponse } from 'msw';
import { FIRST_PARTY_PLUGINS } from '@/shell/plugins/first-party.gen';
import { authenticate, authenticateUnsafe, problem } from './http';

/**
 * Plugins installed into the mock of a Wrapt without plugins, as the start data names them. One
 * with a `web` part is loaded by the page; one without it has its screens in the build (the
 * picture tests compare the two).
 */
let installed: readonly InstalledPluginWeb[] = [];

/** Sets them from `wrapt.mock.installed`, a JSON list, before the worker starts. */
export function installMockPlugins(json: string | null): void {
  installed = json === null ? [] : (JSON.parse(json) as InstalledPluginWeb[]);
}
export const mockInstalled = (): readonly InstalledPluginWeb[] => installed;

/** Whether `word` is the id of an installed plugin or one of its key prefixes. */
export const isMockInstalled = (word: string): boolean =>
  installed.some(
    ({ id }) =>
      id === word || FIRST_PARTY_PLUGINS.find((p) => p.id === id)?.prefixes.includes(word),
  );

/** What the example plugin "Counters" serves (`packages/plugin-web-sdk/examples/counters`). */
const counters = [
  { key: 'CNT-1', name: 'Coffees before the release', value: 14, project_id: null },
  { key: 'CNT-2', name: 'Days without a broken build', value: 23, project_id: null },
];

export const counterHandlers = [
  http.get('/api/v1/counters', () => {
    const auth = authenticate();
    return auth instanceof Response ? auth : HttpResponse.json({ items: counters });
  }),
  http.post('/api/v1/counters/:call', async ({ request, params }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    const counter = counters.find((c) => `${c.key}:add` === params['call']);
    if (!counter) return problem(404, 'not_found', 'Not found');
    counter.value += ((await request.json()) as { amount: number }).amount;
    return new HttpResponse(null, { status: 202 });
  }),
];
