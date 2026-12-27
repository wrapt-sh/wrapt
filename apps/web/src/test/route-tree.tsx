import { parseRef } from '@wrapt/api-client/refs';
import {
  createRootRouteWithContext,
  createRoute,
  useRouterState,
  type AnyRoute,
} from '@tanstack/react-router';
import { z } from 'zod';
import type { routeTree } from '@/routeTree.gen';
import type { ModuleManifest } from '@/shell/sdk';
import {
  adminIndexRouteOptions,
  adminRouteOptions,
  adminSectionRouteOptions,
} from '@/shell/routes/admin';
import { homeRouteOptions } from '@/shell/routes/home';
import { inboxRouteOptions, inboxTabRouteOptions } from '@/shell/routes/inbox';
import { pluginPanelRouteOptions } from '@/shell/routes/plugin-panel';
import { refRouteOptions } from '@/shell/routes/r';
import { rootRouteOptions, type RouterContext } from '@/shell/routes/root';
import { searchRouteOptions } from '@/shell/routes/search';
import { setupRouteOptions } from '@/shell/routes/setup';
import {
  settingsIndexRouteOptions,
  settingsRouteOptions,
  settingsSectionRouteOptions,
} from '@/shell/routes/settings';
import { welcomeRouteOptions } from '@/shell/routes/welcome';

/**
 * What a fixture module route renders: its route id, params, search and hash, so a journey can
 * assert the rendered destination as well as the location (plan 4.10).
 */
export function FixtureDestination() {
  const { id, params, search, hash } = useRouterState({
    select: (s) => {
      const leaf = s.matches[s.matches.length - 1];
      return {
        id: leaf?.routeId ?? '',
        params: leaf?.params ?? {},
        search: leaf?.search ?? {},
        hash: s.location.hash,
      };
    },
  });
  return (
    <section data-testid="fixture-destination" className="flex flex-col gap-1 p-4">
      <h2 className="text-lg font-semibold">Fixture destination</h2>
      <dl className="font-mono text-sm">
        <dt>route</dt>
        <dd data-testid="fixture-route">{id}</dd>
        <dt>params</dt>
        <dd data-testid="fixture-params">{JSON.stringify(params)}</dd>
        <dt>search</dt>
        <dd data-testid="fixture-search">{JSON.stringify(search)}</dd>
        <dt>hash</dt>
        <dd data-testid="fixture-hash">{hash}</dd>
      </dl>
    </section>
  );
}

/** Module routes that validate `t` (a recording position) in their own `validateSearch`. */
const ROUTES_WITH_T = new Set(['/meetings/$ref']);
const withT = z.object({ t: z.number().int().min(0).optional().catch(undefined) });

/** Route patterns a module needs in the test tree: its base path, tabs, and every ref target. */
function modulePatterns(m: ModuleManifest): string[] {
  const patterns = new Set<string>([m.basePath, ...(m.tabs ?? []).map((t) => t.to)]);
  for (const spec of m.refs ?? []) {
    // A plain key and a child ref, so a spec with a child route is exercised on both shapes.
    for (const sample of [`${spec.prefix}-1`, `${spec.prefix}-1/run-1`]) {
      const parsed = parseRef(sample);
      if (parsed.ok && parsed.value.type === 'key') {
        patterns.add(spec.route(sample, parsed.value).to);
      }
    }
  }
  return [...patterns];
}

/**
 * A code-based route tree for tests and stories: the same root and shell route options as the
 * generated tree (so the shell behaves as shipped), plus, for each fixture module, an index
 * route, its tab routes and one route per ref target pattern, each rendering a
 * `FixtureDestination`. It never touches the generated `routeTree`.
 */
export function createTestRouteTree(modules: readonly ModuleManifest[]): typeof routeTree {
  const root = createRootRouteWithContext<RouterContext>()({ ...rootRouteOptions });
  const child = (path: string, options: object, parent: AnyRoute = root): AnyRoute =>
    createRoute({ getParentRoute: () => parent, path, ...options } as never) as AnyRoute;
  // Settings and Admin are layout routes with an index and a `$section` child (as the generated tree).
  const withChildren = (path: string, layout: object, index: object, section: object): AnyRoute => {
    const parent = child(path, layout);
    return parent.addChildren([
      child('/', index, parent),
      child('/$section', section, parent),
    ]) as AnyRoute;
  };

  const shell: AnyRoute[] = [
    child('/', homeRouteOptions),
    child('/inbox', inboxRouteOptions),
    child('/inbox/$tab', inboxTabRouteOptions),
    child('/search', searchRouteOptions),
    child('/welcome', welcomeRouteOptions),
    child('/setup', setupRouteOptions),
    child('/r/$', refRouteOptions),
    child('/plugins/$id/panels/$panel', pluginPanelRouteOptions),
    withChildren(
      '/settings',
      settingsRouteOptions,
      settingsIndexRouteOptions,
      settingsSectionRouteOptions,
    ),
    withChildren('/admin', adminRouteOptions, adminIndexRouteOptions, adminSectionRouteOptions),
  ];

  const seen = new Set<string>();
  const fixtures: AnyRoute[] = [];
  for (const m of modules) {
    for (const pattern of modulePatterns(m)) {
      if (seen.has(pattern)) continue;
      seen.add(pattern);
      fixtures.push(
        child(pattern, {
          component: FixtureDestination,
          ...(ROUTES_WITH_T.has(pattern) ? { validateSearch: withT } : {}),
        }),
      );
    }
  }
  return root.addChildren([...shell, ...fixtures]) as unknown as typeof routeTree;
}
