/**
 * Runs the entry file of a built plugin without a page and prints what the app has to know before
 * it loads the plugin: the modules' names, places in the menu and key prefixes. The shared
 * libraries are stand-ins here, so nothing of the app is needed. Started by `modules.ts`.
 */
import { registerHooks } from 'node:module';
import { pathToFileURL } from 'node:url';
import { SHARED_LIBRARIES } from '../shared.ts';
import type { PluginWebModule } from '../host.ts';

const STAND_IN = `
const any = new Proxy(function () {}, {
  get: (_, key) => (key === Symbol.toPrimitive ? () => '' : key === 'then' ? undefined : any),
  apply: () => any,
  construct: () => any,
});
export const same = (value) => value;
export { any };
`;
/** The names whose answer is read here; everything else is \`any\`. */
const READ: Record<string, string> = { defineModule: 'same' };

registerHooks({
  resolve(specifier, context, next) {
    if (specifier in SHARED_LIBRARIES || specifier === 'wrapt:any') {
      return { url: `wrapt-shared:${specifier}`, shortCircuit: true, format: 'module' };
    }
    return next(specifier, context);
  },
  load(url, context, next) {
    if (!url.startsWith('wrapt-shared:')) return next(url, context);
    const specifier = url.slice('wrapt-shared:'.length);
    const names = SHARED_LIBRARIES[specifier]?.names ?? [];
    const source =
      specifier === 'wrapt:any'
        ? STAND_IN
        : [
            `import { any, same } from 'wrapt:any';`,
            ...names.map((name) =>
              name === 'default'
                ? 'export default any;'
                : `export { ${READ[name] ?? 'any'} as ${name} };`,
            ),
          ].join('\n');
    return { format: 'module', source, shortCircuit: true };
  },
});

interface Manifest extends PluginWebModule {
  refs?: { prefix: string }[];
}

const [entry = ''] = process.argv.slice(2);
const loaded = (await import(pathToFileURL(entry).href)) as {
  default: { modules: Manifest[]; routes: unknown[] };
};
const modules: PluginWebModule[] = loaded.default.modules.map((m) => ({
  id: m.id,
  label: m.label,
  icon: m.icon,
  basePath: m.basePath,
  nav: m.nav,
  prefixes: (m.refs ?? []).map((ref) => ref.prefix),
}));
process.stdout.write(JSON.stringify(modules));
