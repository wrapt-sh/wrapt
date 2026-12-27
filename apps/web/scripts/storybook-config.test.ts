import { loadConfigFromFile, type PluginOption } from 'vite';
import { describe, expect, it } from 'vitest';
import main from '../.storybook/main.ts';

const flat = (plugins: PluginOption[] | undefined): string[] =>
  (plugins ?? []).flatMap((p): string[] =>
    Array.isArray(p)
      ? flat(p as PluginOption[])
      : p && typeof p === 'object' && 'name' in p
        ? [p.name]
        : [],
  );

/** The app's own Vite config as `vite dev` resolves it (Vitest sets VITEST, which hides the router plugin). */
async function appViteConfig() {
  const saved = process.env['VITEST'];
  delete process.env['VITEST'];
  try {
    const loaded = await loadConfigFromFile(
      { command: 'serve', mode: 'development' },
      new URL('../vite.config.ts', import.meta.url).pathname,
    );
    if (!loaded) throw new Error('vite.config.ts not found');
    return loaded.config;
  } finally {
    if (saved !== undefined) process.env['VITEST'] = saved;
  }
}

describe('Storybook Vite config (plan 4.10)', () => {
  it('starts from a config that does contain the plugins to drop', async () => {
    const names = flat((await appViteConfig()).plugins);
    expect(names).toContain('tanstack:router-generator');
    expect(names).toContain('wrapt:font-preload');
  });

  it('removes the TanStack router plugins and the font preload, keeps React and Tailwind', async () => {
    const base = await appViteConfig();
    const viteFinal = main.viteFinal;
    if (typeof viteFinal !== 'function') throw new Error('main.ts must define viteFinal');
    const resolved = await viteFinal(base, { presets: {} } as never);
    const names = flat(resolved.plugins);
    expect(names.filter((n) => n.startsWith('tanstack'))).toEqual([]);
    expect(names).not.toContain('wrapt:font-preload');
    expect(names).toContain('vite:react-babel');
    expect(names.some((n) => n.startsWith('@tailwindcss/vite'))).toBe(true);
  });

  it('serves the stories from src and uses the a11y and vitest addons', () => {
    expect(main.stories).toEqual(['../src/**/*.stories.tsx']);
    expect(main.addons).toEqual(['@storybook/addon-a11y', '@storybook/addon-vitest']);
  });
});
