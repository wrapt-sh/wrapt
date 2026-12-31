import { screen, waitFor, within } from '@testing-library/react';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { FIRST_PARTY_PLUGINS } from '@/shell/plugins/first-party.gen';
import { missingPluginAt, missingPluginOfRef } from '@/shell/plugins/missing';
import { createModuleRegistry } from '@/shell/registry';
import type { ModuleManifest } from '@/shell/sdk';
import { entryOf } from '../fixtures/run-time-plugins';
import { coreServer, openCore, setupCoreTests } from './core-app';

setupCoreTests();

/** The server says that a plugin is installed, in `state`; it answers after the page is drawn. */
const isInstalled = (id: string, state: string) => {
  coreServer.use(
    http.get('/api/v1/plugins/availability', async () => {
      await new Promise((done) => setTimeout(done, 50));
      const threads = { id: 'threads', state: 'enabled' };
      return HttpResponse.json({ items: [threads, { id, state }] });
    }),
  );
};

describe('one of our plugins that is installed', () => {
  it.each(['/tasks/T-12', '/r/T-12'])('%s says that it is switched off', async (path) => {
    isInstalled('tasks', 'disabled');
    await openCore(path);
    expect(await screen.findByRole('heading', { name: 'Tasks is not available' })).toBeVisible();
    expect(screen.queryByText(/is not installed/)).toBeNull();
  });

  it('offers to load a page again that was opened before it was there', async () => {
    isInstalled('tasks', 'enabled');
    await openCore('/tasks/T-12');
    const heading = { name: 'Tasks is not on this page yet' };
    expect(await screen.findByRole('heading', heading)).toBeVisible();
    expect(screen.queryByText(/is not installed/)).toBeNull();
  });

  it('is asked about an item when it is on, although it has no page here', async () => {
    isInstalled('directory', 'enabled');
    const name = 'Northwind Pottery';
    coreServer.use(
      http.get('/api/v1/refs/:ref', ({ params }) =>
        HttpResponse.json({
          ref: params['ref'],
          canonical_ref: params['ref'],
          state: 'active',
          module: 'directory',
          entity_type: 'company',
          title: name,
          can_restore: false,
        }),
      ),
    );
    await openCore('/r/C-3');
    expect(await screen.findByRole('heading', { name })).toBeVisible();
    expect(screen.queryByText(/is not installed|not on this page/)).toBeNull();
  });

  it('is not called missing in the drawer of a page', async () => {
    isInstalled('tasks', 'disabled');
    await openCore('/?peek=T-12');
    const drawer = await screen.findByRole('dialog');
    await waitFor(() => {
      expect(within(drawer).getAllByText('Not found')).not.toHaveLength(0);
    });
    expect(within(drawer).queryByText(/is not installed/)).toBeNull();
  });

  it('is there when the page loaded its screens', () => {
    const tasks = FIRST_PARTY_PLUGINS.find((plugin) => plugin.id === 'tasks');
    const entityQuery = (ref: string) => ({
      queryKey: ['tasks', 'entity', ref],
      queryFn: () => Promise.resolve(null),
    });
    const refs = [{ prefix: 'T', route: () => ({ to: '/tasks' }), entityQuery }];
    const loaded = entryOf('tasks', { refs } as unknown as Partial<ModuleManifest>);
    const without = createModuleRegistry([]);
    const withTasks = createModuleRegistry([...loaded.modules] as ModuleManifest[]);
    expect(missingPluginAt('/tasks/T-12', without)).toBe(tasks);
    expect(missingPluginOfRef('T-12', without)).toBe(tasks);
    expect(missingPluginAt('/tasks/T-12', withTasks)).toBeUndefined();
    expect(missingPluginOfRef('T-12', withTasks)).toBeUndefined();
  });
});
