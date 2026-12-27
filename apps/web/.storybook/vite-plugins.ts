import type { PluginOption } from 'vite';

/**
 * Plugins of vite.config.ts that Storybook must not run.
 * - The TanStack router plugins generate and rewrite `src/routeTree.gen.ts` and code-split route
 *   files; stories mount route options directly and must never write the tree.
 * - `wrapt:font-preload` is build-only and throws when the font files are not in the bundle.
 */
const isExcluded = (name: string): boolean =>
  name.startsWith('tanstack') || name === 'wrapt:font-preload';

/** Removes the excluded plugins by name, at any depth of the (possibly nested) plugin array. */
export function dropStorybookPlugins(plugins: PluginOption[] | undefined): PluginOption[] {
  const walk = (list: PluginOption[]): PluginOption[] =>
    list.flatMap((p): PluginOption[] => {
      if (Array.isArray(p)) return [walk(p as PluginOption[])];
      if (p && typeof p === 'object' && 'name' in p && isExcluded(p.name)) return [];
      return [p];
    });
  return walk(plugins ?? []);
}
