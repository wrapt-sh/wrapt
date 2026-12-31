import type { PluginWebEntry } from '@wrapt/plugin-web-sdk/host';
import { routeTree } from '@/routeTree.gen';
import type { ModuleContribution } from '../sdk/extension-points';
import type { ModuleManifest } from '../sdk/manifest';
import { isChunkLoadError } from '../system/version-store';
import { fitTogether, onePerPoint } from './fit';
import {
  problemOf,
  sdkProblem,
  standIn,
  withoutMenu,
  type PluginProblem,
  type PluginScreens,
  type PluginWithScreens,
} from './installed';
import { checkPluginRoutes, pathOf, type ModuleRoute } from './routes';

/** How the browser gets a plugin's files; tests replace it. */
export interface PluginLoader {
  /** Puts the one copy of the shared libraries in place, for the files of the import map. */
  provideShared: () => Promise<void>;
  importEntry: (url: string) => Promise<unknown>;
  /** Asks for files without running them. */
  preload: (urls: readonly string[]) => void;
  /** Adds a style sheet after the app's own; resolves when it is there. */
  addSheet: (url: string) => Promise<void>;
  /** The longest wait for one plugin. */
  timeoutMs: number;
}

/** A file of the plugin did not come. Every other error is one of its code. */
class NotArrived extends Error {}

const link = (rel: string, href: string): HTMLLinkElement => {
  const element = document.createElement('link');
  element.rel = rel;
  element.href = href;
  document.head.append(element);
  return element;
};

export const browserLoader: PluginLoader = {
  provideShared: async () => {
    (await import('./shared')).provideShared();
  },
  importEntry: (url) => import(/* @vite-ignore */ url) as Promise<unknown>,
  preload: (urls) => {
    for (const url of urls) link('modulepreload', url);
  },
  addSheet: (url) =>
    new Promise((resolve, reject) => {
      const sheet = link('stylesheet', url);
      sheet.onload = () => {
        resolve();
      };
      sheet.onerror = () => {
        sheet.remove();
        reject(new NotArrived(`${url} did not load`));
      };
    }),
  timeoutMs: 10_000,
};

function inTime<T>(work: Promise<T>, ms: number): Promise<T> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      reject(new NotArrived(`no answer after ${String(ms / 1000)} seconds`));
    }, ms);
    work.then(resolve, reject).finally(() => {
      clearTimeout(timer);
    });
  });
}

const messageOf = (error: unknown): string =>
  error instanceof Error ? error.message : String(error);

/** The entry's manifests and routes, once they are what the start data said. */
function readEntry(
  plugin: PluginWithScreens,
  loaded: unknown,
): { modules: ModuleManifest[]; routes: readonly ModuleRoute[] } {
  const entry = (loaded as { default?: Partial<PluginWebEntry> } | undefined)?.default;
  if (!Array.isArray(entry?.modules) || !Array.isArray(entry.routes)) {
    throw new Error('Its entry file has no list of modules and routes.');
  }
  const modules = (entry.modules as ModuleManifest[]).map((m) => ({ ...m, plugin: plugin.id }));
  const routes = entry.routes as readonly ModuleRoute[];
  const added = modules.flatMap((m) => m.contributes ?? []) as (ModuleContribution | null)[];
  if (!added.every((contribution) => typeof contribution?.point === 'string')) {
    throw new Error('It adds something to another plugin that was not made with "contribute".');
  }
  const bases = modules.map((m) => m.basePath);
  for (const route of routes) {
    const path = pathOf(route);
    if (!bases.some((base) => path === base || path.startsWith(`${base}/`))) {
      throw new Error(`Its page "${path}" is outside of ${bases.join(', ')}.`);
    }
  }
  checkPluginRoutes(routeTree, routes);
  return { modules, routes };
}

/**
 * Loads the screens of the installed plugins, all at once, and never throws: a plugin that does not
 * fit, does not arrive or breaks a rule of the app is replaced by a stand-in, and the rest goes on.
 * `own` are the modules of the app's build; they are checked together with the plugins'.
 */
export async function loadPluginScreens(
  plugins: readonly PluginWithScreens[],
  own: readonly ModuleManifest[],
  loader: PluginLoader = browserLoader,
): Promise<PluginScreens> {
  const problems = new Map<string, PluginProblem>();
  const fitting = plugins.filter((plugin) => {
    const problem = sdkProblem(plugin);
    if (problem) problems.set(plugin.id, problem);
    return !problem;
  });

  loader.preload(fitting.flatMap(({ web }) => [web.entry, ...web.preload]));
  // The shared libraries must be in place before the first plugin's code asks for them.
  const shared = fitting.length > 0 ? loader.provideShared() : Promise.resolve();
  const arrived = await Promise.all(
    fitting.map(async (plugin) => {
      try {
        const files = Promise.all([
          shared.then(() => loader.importEntry(plugin.web.entry)),
          ...plugin.web.styles.map(loader.addSheet),
        ]);
        const [loaded] = await inTime(files, loader.timeoutMs);
        return { plugin, ...readEntry(plugin, loaded) };
      } catch (error) {
        const missing = error instanceof NotArrived || isChunkLoadError(error);
        const kind = missing ? 'unreachable' : 'broken';
        problems.set(plugin.id, problemOf(plugin, kind, messageOf(error)));
        console.error(`The screens of the plugin ${plugin.id} did not load`, error);
        return undefined;
      }
    }),
  );

  const arrivals = arrived.filter((one) => one !== undefined);
  const { kept, errors } = fitTogether(own, arrivals);
  for (const [{ plugin }, error] of errors) {
    problems.set(plugin.id, problemOf(plugin, 'broken', messageOf(error)));
    console.error(`The plugin ${plugin.id} does not fit into this Wrapt`, error);
  }
  const { modules, refused } = onePerPoint(own, kept);

  // The others keep their places, which say why. A tab without the module it belongs to is not in
  // the menu, only at its address. If its address is taken as well, only Admin names the problem.
  const stands = plugins
    .filter(({ id }) => problems.has(id))
    .map((plugin) => ({ plugin, modules: plugin.web.modules.map((m) => standIn(plugin.id, m)) }));
  const inMenu = fitTogether([...own, ...modules], stands).kept;
  const hidden = stands
    .filter((stand) => !inMenu.includes(stand))
    .map((stand) => ({ ...stand, modules: stand.modules.map(withoutMenu) }));
  modules.push(...inMenu.flatMap((stand) => stand.modules));
  modules.push(...fitTogether([...own, ...modules], hidden).kept.flatMap((stand) => stand.modules));
  return { modules, routes: kept.flatMap((one) => one.routes), problems, refused };
}
