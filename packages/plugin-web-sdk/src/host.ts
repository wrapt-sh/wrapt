/**
 * What the web app reads of the SDK: its version, the rule that decides whether a plugin fits, and
 * the shape of what a built plugin says about itself. No Node code here: this is part of the app.
 */

/** The version of the SDK, the same as in package.json (a test compares them). */
export const SDK_VERSION = '0.1.0';

/** Where the app keeps the one copy of the shared libraries for the files of the import map. */
export const SHARED_KEY = 'wrapt.plugin-web-sdk';

/** How a module of a plugin is placed in the menu, as in its manifest. */
export interface PluginWebNav {
  placement: 'top' | 'tab' | 'hidden';
  order: number;
  parent?: string;
}

/** What the app shows of a module when its code did not load. */
export interface PluginWebModule {
  id: string;
  label: string;
  icon: string;
  basePath: `/${string}`;
  nav: PluginWebNav;
  /** The prefixes of its entities (`CT`). */
  prefixes: readonly string[];
}

/**
 * `web/plugin-web.json` of a package, written by `wrapt-plugin-web build`. The paths are relative to
 * the folder it is in.
 */
export interface PluginWebFile {
  /** The version of the SDK the plugin was built with. */
  sdk: string;
  /** The JavaScript module that the app loads. */
  entry: string;
  /** What `entry` imports at once: the browser may ask for these files in the same moment. */
  preload: readonly string[];
  styles: readonly string[];
  modules: readonly PluginWebModule[];
}

/** An installed plugin that is on, as the start data names it (`bootstrap.plugins`). */
export interface InstalledPluginWeb {
  id: string;
  name: string;
  version: string;
  /** `plugin-web.json` of this version, with paths from the root; absent when it has no screens. */
  web?: PluginWebFile;
}

/** The default export of a plugin's entry file. The builder writes it. */
export interface PluginWebEntry {
  /** Manifests (`defineModule`). */
  modules: readonly unknown[];
  /** Routes (`pluginRoute`). */
  routes: readonly unknown[];
}

function parts(version: string): [number, number, number] | undefined {
  const match = /^(\d+)\.(\d+)\.(\d+)(?:[-+].*)?$/.exec(version);
  if (!match) return undefined;
  return [Number(match[1]), Number(match[2]), Number(match[3])];
}

/**
 * Whether a plugin built with SDK `plugin` runs in an app with SDK `app`. Both must be of the same
 * major version (before 1.0 a new minor version is a major change, as in Semantic Versioning), and
 * the app's must not be the older one, because the plugin may use what came later.
 */
export function sdkFit(app: string, plugin: string): 'fits' | 'plugin_older' | 'plugin_newer' {
  const a = parts(app);
  const p = parts(plugin);
  if (!a || !p) return 'plugin_older';
  const major = ([x, y]: [number, number, number]): number => (x === 0 ? y : x * 1_000_000);
  if (major(p) !== major(a)) return major(p) > major(a) ? 'plugin_newer' : 'plugin_older';
  const [, aMinor, aPatch] = a;
  const [, pMinor, pPatch] = p;
  const newer = pMinor !== aMinor ? pMinor > aMinor : pPatch > aPatch;
  return newer ? 'plugin_newer' : 'fits';
}
