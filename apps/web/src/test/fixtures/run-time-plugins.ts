import { SDK_VERSION, type PluginWebEntry } from '@wrapt/plugin-web-sdk/host';
import { createElement } from 'react';
import { vi } from 'vitest';
import type { PluginWithScreens } from '@/shell/plugin-host/installed';
import type { PluginLoader } from '@/shell/plugin-host/load';
import { pluginRoute } from '@/shell/plugin-host/plugin-route';
import { defineModule, type ModuleManifest } from '@/shell/sdk';

/** An installed plugin as the start data names it: `counters` with one module of the same id. */
export function installed(id: string, change: Partial<PluginWithScreens['web']> = {}) {
  const name = id.charAt(0).toUpperCase() + id.slice(1);
  const root = `/plugins/${id}/1.0.0`;
  return {
    id,
    name,
    version: '1.0.0',
    web: {
      sdk: SDK_VERSION,
      entry: `${root}/entry.js`,
      preload: [`${root}/part.js`],
      styles: [`${root}/style.css`],
      modules: [
        {
          id,
          label: name,
          icon: id,
          basePath: `/${id}` as const,
          nav: { placement: 'top' as const, order: 200 },
          prefixes: [],
        },
      ],
      ...change,
    },
  } satisfies PluginWithScreens;
}

/** The entry file of `installed(id)`: a list page and a page of one item. */
export function entryOf(id: string, manifest: Partial<ModuleManifest> = {}): PluginWebEntry {
  const module = defineModule({
    id,
    label: id.charAt(0).toUpperCase() + id.slice(1),
    icon: id,
    basePath: `/${id}`,
    nav: { placement: 'top', order: 200 },
    ...manifest,
  });
  const List = () => createElement('h2', null, `All ${id}`);
  const Item = () => createElement('h2', null, `Item ${item.useParams().key}`);
  const list = pluginRoute(`/${id}/`)({ component: List });
  const item = pluginRoute(`/${id}/$key`)({ component: Item });
  return { modules: [module], routes: [list, item] };
}

/** A loader that serves entry files from memory and records what it is asked for. */
export function memoryLoader(entries: Record<string, unknown>) {
  const asked: string[] = [];
  const loader: PluginLoader = {
    provideShared: vi.fn(() => {
      asked.push('shared');
      return Promise.resolve();
    }),
    preload: vi.fn(),
    importEntry: vi.fn((url: string) => {
      asked.push(url);
      const entry = Object.entries(entries).find(([id]) => url.startsWith(`/plugins/${id}/`))?.[1];
      if (entry === undefined) {
        return Promise.reject(new TypeError(`Failed to fetch dynamically imported module: ${url}`));
      }
      return entry instanceof Error ? Promise.reject(entry) : Promise.resolve({ default: entry });
    }),
    addSheet: vi.fn((url: string) => {
      asked.push(url);
      return Promise.resolve();
    }),
    timeoutMs: 10_000,
  };
  return { loader, asked };
}
