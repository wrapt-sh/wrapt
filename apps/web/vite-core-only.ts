import { dirname, join, relative, resolve, sep } from 'node:path';
import type { Plugin } from 'vite';
import { defaultLockFile, defaultPluginsDir } from './scripts/web-paths.ts';

/** What the shell holds for one plugin only and what leaves with it: the contacts and mail. */
const SHELL_PARTS_OF_PLUGINS = [
  'src/shell/directory/',
  'src/shell/mail/',
  'src/shell/review/Outreach',
];

/** The beginnings of the paths of code that belongs to a plugin outside the core. */
export async function pluginPaths(root: string): Promise<string[]> {
  // Loaded here: it brings TypeScript, which no other build needs.
  const { coreEntries, readPluginLock, resolveWebModules } = await import('./scripts/route-gen.ts');
  const lockFile = defaultLockFile(root);
  const core = new Set(coreEntries(lockFile).map((entry) => entry.id));
  const others = readPluginLock(lockFile).filter((entry) => !core.has(entry.id));
  const web = resolveWebModules(root, others, defaultPluginsDir(root));
  return [
    ...web.map((module) => dirname(module.manifestFile) + sep),
    ...SHELL_PARTS_OF_PLUGINS.map((part) => join(root, part)),
  ];
}

/** A chunk of the bundle, as far as the check reads it. */
interface Chunk {
  type: string;
  modules?: Record<string, { renderedLength: number; code?: string | null }>;
}

/** What the bundler may leave of a file whose code is gone: a comment, and names for its imports. */
const LEFTOVER = /^(?:\/\/.*|var \w+ = \/\* @__PURE__ \*\/ __toESM\(require_\w+\(\), 1\);)?$/;

const hasCode = ({ renderedLength, code }: { renderedLength: number; code?: string | null }) =>
  renderedLength > 0 && (code?.split('\n').some((line) => !LEFTOVER.test(line)) ?? true);

/** The files under `paths` that have code in the bundle. An import that is dropped whole is none. */
export function filesInBundle(
  bundle: Readonly<Record<string, Chunk>>,
  paths: readonly string[],
): string[] {
  const found = Object.values(bundle).flatMap((chunk) =>
    Object.entries(chunk.modules ?? {})
      .filter(([, module]) => hasCode(module))
      .map(([id]) => resolve(id.split('?')[0] ?? id))
      .filter((file) => paths.some((path) => file.startsWith(path))),
  );
  return [...new Set(found)].sort();
}

/**
 * Keeps the class names of plugins out of the core's style sheet: Tailwind reads every file of the
 * app, also those that are in no chunk. A plugin brings its own sheet. Before Tailwind in the list.
 */
export function coreStyles(root: string): Plugin {
  return {
    name: 'wrapt:core-styles',
    apply: 'build',
    enforce: 'pre',
    transform: {
      order: 'pre',
      filter: { id: /\/packages\/ui\/src\/styles\.css$/ },
      async handler(code) {
        const paths = [...(await pluginPaths(root)), join(root, 'src/test/')];
        const rules = paths.map((path) => (path.endsWith(sep) ? `${path}**/*` : `${path}*`));
        return `${code}\n${rules.map((rule) => `@source not ${JSON.stringify(rule)};`).join('\n')}\n`;
      },
    },
  };
}

/** Fails the core build when code of a plugin is in it. */
export function coreOnly(root: string): Plugin {
  return {
    name: 'wrapt:core-only',
    apply: 'build',
    async generateBundle(_options, bundle) {
      const files = filesInBundle(bundle, await pluginPaths(root));
      if (files.length === 0) return;
      this.error(
        `The core build has code of plugins that are not part of it:\n${files
          .map((file) => `  ${relative(root, file)}`)
          .join('\n')}\nPut \`!__WRAPT_CORE__ &&\` in front of the condition that leads to it.`,
      );
    },
  };
}
