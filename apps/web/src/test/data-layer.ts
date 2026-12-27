/**
 * Test helpers for the data layer: controllable fetches, a fake realtime coverage, and a layer
 * built over a real `QueryClient` and a small registry. Fictional data only.
 */
import type { QueryClient, QueryKey } from '@tanstack/react-query';
import { entityKey, type FetchResultLike } from '@wrapt/api-client/query';
import { createAppQueryClient } from '@/data/query-client';
import { createDataLayer, type DataLayer, type DataLayerDeps } from '@/data/layer';
import { setDataLayer } from '@/data/current';
import type { Coverage } from '@/data/coverage';
import { entityQueryOptions } from '@/data/bound-queries';
import { createModuleRegistry } from '@/shell/registry';
import { defineModule } from '@/shell/sdk/manifest';

export interface Task extends Record<string, unknown> {
  ref: string;
  id: string;
  version: number;
  updated_at: string;
  title: string;
  status: string;
}

export function task(n: number, version: number, fields: Partial<Task> = {}): Task {
  return {
    ref: `T-${String(n)}`,
    id: `0198f0c0-0000-7000-8000-${String(n).padStart(12, '0')}`,
    version,
    updated_at: `2026-10-23T10:00:0${String(version % 10)}Z`,
    title: `Task ${String(n)}`,
    status: 'todo',
    ...fields,
  };
}

export interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (reason: unknown) => void;
}

export function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/** A successful typed-client result. */
export function ok<T>(
  data: T,
  init: { noStore?: boolean; status?: number } = {},
): FetchResultLike<T> {
  return {
    data,
    response: new Response(null, {
      status: init.status ?? 200,
      headers: init.noStore ? { 'Cache-Control': 'no-store' } : {},
    }),
  };
}

/** A problem+json result (ADR-0004). */
export function problem(
  status: number,
  code: string,
  extra: Record<string, unknown> = {},
): FetchResultLike<never> {
  return {
    error: {
      type: `https://wrapt.example/problems/${code}`,
      title: code,
      status,
      code,
      ...extra,
    },
    response: new Response(null, { status }),
  };
}

export interface FakeCoverage extends Coverage {
  covered: Set<string>;
  /** Marks topics covered and settles pending `whenCovered` calls. */
  cover: (...topics: string[]) => void;
  topicMap: (key: QueryKey) => string[];
}

/** Topic mapping by the key convention (entity, list), coverage under test control. */
export function fakeCoverage(): FakeCoverage {
  const covered = new Set<string>();
  const waiters: { topics: readonly string[]; done: (ok: boolean) => void }[] = [];
  const all = (topics: readonly string[]): boolean => topics.every((t) => covered.has(t));
  const c: FakeCoverage = {
    covered,
    topicMap: (key) => {
      const [, kind, third] = key as unknown[];
      if (kind === 'entity') return [`entity:${String(third)}`];
      if (kind === 'list') return [`collection:${String(third)}`];
      return [];
    },
    topicsFor: (key) => c.topicMap(key),
    isCovered: (t) => covered.has(t),
    whenCovered: (topics, { timeoutMs }) =>
      all(topics)
        ? Promise.resolve(true)
        : new Promise((done) => {
            const w = { topics, done };
            waiters.push(w);
            setTimeout(() => {
              const i = waiters.indexOf(w);
              if (i >= 0) waiters.splice(i, 1);
              done(false);
            }, timeoutMs);
          }),
    cover: (...topics) => {
      for (const t of topics) covered.add(t);
      for (const w of [...waiters]) {
        if (all(w.topics)) {
          waiters.splice(waiters.indexOf(w), 1);
          w.done(true);
        }
      }
    },
  };
  return c;
}

/** The app's client (mutation defaults included) with queries that do not retry. */
export function newQueryClient(): QueryClient {
  const client = createAppQueryClient();
  const defaults = client.getDefaultOptions();
  client.setDefaultOptions({
    ...defaults,
    queries: { ...defaults.queries, retry: false, gcTime: Infinity },
  });
  return client;
}

/** `tasks` (prefix T) and a gated `crm` (prefix C): the specs build their queries with the factories. */
export function testRegistry(
  fetchTask: (ref: string, signal: AbortSignal) => Promise<FetchResultLike<Task>>,
) {
  const tasks = defineModule({
    id: 'tasks',
    label: 'Tasks',
    icon: 'tasks',
    basePath: '/tasks',
    nav: { placement: 'top', order: 20 },
    refs: [
      {
        prefix: 'T',
        kind: 'task',
        collection: 'tasks',
        route: (ref) => ({ to: '/tasks/$ref', params: { ref } }),
        entityQuery: (ref) =>
          entityQueryOptions({
            module: 'tasks',
            ref,
            fetch: (signal) => fetchTask(ref, signal),
          }),
        ChipIcon: () => null,
      },
    ],
  });
  const crm = defineModule({
    id: 'crm',
    label: 'CRM',
    icon: 'crm',
    basePath: '/crm',
    nav: { placement: 'top', order: 60 },
    gate: { feature: 'module.crm' },
    refs: [
      {
        prefix: 'C',
        kind: 'company',
        collection: 'companies',
        route: (ref) => ({ to: '/crm/$ref', params: { ref } }),
        entityQuery: (ref) => ({
          queryKey: entityKey('crm', ref) as readonly ['crm', 'entity', string],
        }),
        ChipIcon: () => null,
      },
    ],
  });
  return createModuleRegistry([tasks, crm]);
}

export interface TestLayer {
  layer: DataLayer;
  queryClient: QueryClient;
  coverage: FakeCoverage;
  /** Callbacks the layer scheduled (the re-invalidation after an exhausted re-send). */
  scheduled: (() => void)[];
}

export interface MakeLayerOptions extends Partial<DataLayerDeps> {
  fetchTask?: (ref: string, signal: AbortSignal) => Promise<FetchResultLike<Task>>;
  features?: readonly string[];
}

/** A layer over a fresh `QueryClient`, installed as the current layer. */
export function makeLayer(options: MakeLayerOptions = {}): TestLayer {
  const queryClient = newQueryClient();
  const coverage = fakeCoverage();
  const scheduled: (() => void)[] = [];
  const fetchTask =
    options.fetchTask ?? (() => Promise.reject(new Error('fetchTask is not set for this test')));
  const layer = createDataLayer(queryClient, {
    registry: testRegistry((ref, signal) => fetchTask(ref, signal)),
    viewer: () => ({ role: 'member', features: options.features ?? [] }),
    coverage,
    schedule: (fn) => scheduled.push(fn),
    ...options,
  });
  setDataLayer(layer);
  return { layer, queryClient, coverage, scheduled };
}
