import type { Bootstrap } from '@wrapt/api-client/platform';
import { changeFrame, createMockRealtimeServer } from '@wrapt/api-client/realtime/testing';
import { QueryObserver } from '@tanstack/react-query';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { BootStepResult } from '@/boot/boot';
import { createFakeLocation } from '@/boot/location';
import { modules } from '@/modules';
import { createModuleRegistry } from '@/shell/registry';
import { mockBootstrap } from '@/shell/mocks/user';
import { createMaintenanceStore } from '@/shell/system/maintenance-store';
import { createStatusStore } from '@/shell/system/status-store';
import { createVersionStore } from '@/shell/system/version-store';
import { createStubApi } from '@/data/api';
import { sessionStore } from '@/data/session';
import { newQueryClient } from '../data-layer';
import type { DataLayer } from '@/data/layer';
import { createMemoryStore } from '@/data/persistence';
import { createPersistenceStep } from '@/data/persistence-step';
import { createRealtimeStep, registryFromLayer } from '@/data/realtime';

const loops = modules.find((m) => m.id === 'loops');
if (!loops) throw new Error('the loops module is not registered');

/** AG7b B1 (D4): child refs resolve to the child collection, through the real bridge. */
const RELEASE = '2026.10.25';

describe('registryFromLayer: child collections (C16 RefSpec.childCollections)', () => {
  const layer = { registry: createModuleRegistry([loops]) } as unknown as DataLayer;
  const registry = registryFromLayer(layer);

  it('maps a run ref to loop_runs', () => {
    expect(registry.entityFor('L-3/run-42')).toEqual({ module: 'loops', collection: 'loop_runs' });
  });

  it('maps the loop itself to loops', () => {
    expect(registry.entityFor('L-3')).toEqual({ module: 'loops', collection: 'loops' });
  });

  it('falls back to the parent collection for a child kind the spec does not name', () => {
    expect(registry.entityFor('L-3/other-1')).toEqual({ module: 'loops', collection: 'loops' });
  });
});

describe('a change frame on collection:loop_runs through the real bridge', () => {
  const cleanups: (() => void)[] = [];
  beforeEach(() => {
    sessionStore
      .getState()
      .setSession({ csrfToken: 'c', userId: mockBootstrap.user.id, role: 'admin' });
  });
  afterEach(() => {
    for (const c of cleanups.splice(0)) c();
    sessionStore.getState().reset();
  });

  it('refetches the loop_runs list and not the loops list', async () => {
    const server = createMockRealtimeServer({ feedSeq: 120 });
    const queryClient = newQueryClient();
    const bootstrap: Bootstrap = mockBootstrap;
    const context = {
      bootstrap,
      api: createStubApi({ getBootstrap: () => Promise.resolve(bootstrap) }),
      queryClient,
      location: createFakeLocation('/loops'),
    };
    const results: BootStepResult[] = [];
    for (const step of [
      createPersistenceStep({ store: createMemoryStore(), modules: [loops], release: RELEASE }),
      createRealtimeStep({
        WebSocket: server.WebSocket,
        release: RELEASE,
        status: createStatusStore(),
        version: createVersionStore(RELEASE),
        maintenance: createMaintenanceStore(),
      }),
    ]) {
      const r = await step(context);
      if (r) results.push(r);
    }
    cleanups.push(() => {
      for (const r of results.reverse()) r.dispose?.();
    });
    await server.flush();

    const runsFetch = vi.fn(() => Promise.resolve({ items: [] }));
    const listFetch = vi.fn(() => Promise.resolve({ items: [] }));
    const observe = (queryKey: unknown[], queryFn: () => Promise<unknown>) => {
      const observer = new QueryObserver(queryClient, { queryKey, queryFn });
      cleanups.push(observer.subscribe(() => undefined));
    };
    observe(['loops', 'list', 'loop_runs', { key: 'L-3' }], runsFetch);
    observe(['loops', 'list', 'loops', {}], listFetch);
    await vi.waitFor(() => {
      expect(runsFetch).toHaveBeenCalledTimes(1);
      expect(listFetch).toHaveBeenCalledTimes(1);
    });
    await server.flush();

    const sub = server.subId('collection:loop_runs');
    expect(sub).toBeDefined();
    server.emit(
      changeFrame({
        ref: 'L-3/run-42',
        event_type: 'loops.run.started',
        op: 'updated',
        version: 1,
        subs: [sub ?? 's?'],
      }),
    );
    await vi.waitFor(
      () => {
        expect(runsFetch).toHaveBeenCalledTimes(2);
      },
      { timeout: 5000 },
    );
    await new Promise((r) => setTimeout(r, 400));
    expect(listFetch).toHaveBeenCalledTimes(1);
  });
});
