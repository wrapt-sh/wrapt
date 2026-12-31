import {
  SDK_VERSION,
  sdkFit,
  type InstalledPluginWeb,
  type PluginWebFile,
  type PluginWebModule,
} from '@wrapt/plugin-web-sdk/host';
import type { ModuleManifest } from '../sdk/manifest';
import type { ModuleRoute } from './routes';

/** Why the screens of an installed plugin are not here. */
export interface PluginProblem {
  plugin: Pick<InstalledPluginWeb, 'id' | 'name' | 'version'>;
  /**
   * `older`, `newer`: it was built for another version of the SDK, and none of its code ran.
   * `unreachable`: its files did not arrive. `broken`: they arrived, and do not work here.
   * `added`: the server has it, and this page started without it.
   */
  kind: 'older' | 'newer' | 'unreachable' | 'broken' | 'added';
  /** For Admin and the console: the versions, the address or the error. */
  detail: string;
  /** What to ask for again. */
  entry: string;
}

/** Something a plugin adds to an extension point for one, where another has the place. */
export interface RefusedContribution {
  point: string;
  /** The name of the plugin that has the place. */
  holder: string;
}

/** What the plugins that are loaded while the app runs add to it. */
export interface PluginScreens {
  /** The manifests of the loaded ones, and a stand-in for each module of the others. */
  modules: readonly ModuleManifest[];
  routes: readonly ModuleRoute[];
  /** By plugin id. */
  problems: ReadonlyMap<string, PluginProblem>;
  /** What was left out of plugins that are loaded, by plugin id. */
  refused: ReadonlyMap<string, readonly RefusedContribution[]>;
}

/** An installed plugin that has screens. */
export type PluginWithScreens = InstalledPluginWeb & { web: PluginWebFile };

const isText = (value: unknown): value is string => typeof value === 'string';

const isModule = (value: Partial<PluginWebModule> | null): boolean =>
  [value?.id, value?.label, value?.icon, value?.basePath].every(isText) &&
  typeof value?.nav === 'object' &&
  (value.nav as object | null) !== null;

/** Whether a description is whole, and all its files are ones of this plugin. */
function isWhole(id: string, web: Partial<PluginWebFile> | null | undefined): boolean {
  const { sdk, entry, preload, styles, modules } = web ?? {};
  if (![preload, styles, modules].every(Array.isArray)) return false;
  const files: unknown[] = [entry, ...(preload ?? []), ...(styles ?? [])];
  return (
    isText(sdk) &&
    files.every((file) => isText(file) && file.startsWith(`/plugins/${id}/`)) &&
    !files.some((file) => String(file).split('/').includes('..')) &&
    (modules ?? []).every(isModule)
  );
}

/**
 * The plugins with screens that the start data names. `plugins` is not in the API description of
 * every server, and the description comes from the plugin's package. A page must start with any
 * answer, so an entry of another shape is left out.
 */
export function pluginsWithScreens(bootstrap: object): readonly PluginWithScreens[] {
  const { plugins } = bootstrap as { plugins?: unknown };
  if (!Array.isArray(plugins)) return [];
  return (plugins as (Partial<InstalledPluginWeb> | null)[]).filter(
    (p): p is PluginWithScreens => isText(p?.id) && isWhole(p.id, p.web),
  );
}

/** One word for the plugins and their versions that a page started with, to notice a change. */
export const pluginsKey = (bootstrap: object): string =>
  pluginsWithScreens(bootstrap)
    .map((p) => `${p.id}@${p.version}`)
    .sort()
    .join(' ');

/** Refuses a plugin that was built for another version of the SDK, before its code is asked for. */
export function sdkProblem(
  plugin: PluginWithScreens,
  app = SDK_VERSION,
): PluginProblem | undefined {
  const fit = sdkFit(app, plugin.web.sdk);
  if (fit === 'fits') return undefined;
  return problemOf(
    plugin,
    fit === 'plugin_newer' ? 'newer' : 'older',
    `It was built with version ${plugin.web.sdk} of the plugin SDK. This Wrapt has ${app}.`,
  );
}

export const problemOf = (
  { id, name, version, web }: PluginWithScreens,
  kind: PluginProblem['kind'],
  detail: string,
): PluginProblem => ({ plugin: { id, name, version }, kind, detail, entry: web.entry });

/**
 * The module in the menu when its code is not here: its place explains why. It claims no entities,
 * so that links to them stay plain text.
 */
export const standIn = (plugin: string, module: PluginWebModule): ModuleManifest => ({
  id: module.id,
  plugin,
  label: module.label,
  icon: module.icon,
  basePath: module.basePath,
  nav: module.nav as ModuleManifest['nav'],
});

/** A stand-in that has no place in the menu: its address still explains why. */
export const withoutMenu = (module: ModuleManifest): ModuleManifest => ({
  ...module,
  nav: { placement: 'hidden', order: module.nav.order },
});
