import { unwrap } from '@wrapt/api-client/query';
import { registerClearHook } from '@/data/session';
import {
  batchGetPeople,
  normaliseHandle,
  type PeopleApi,
  type Person,
  type PersonKey,
} from './api';

interface Waiter {
  detach: () => void;
}
interface Entry {
  key: PersonKey;
  promise: Promise<Person | null>;
  resolve: (person: Person | null) => void;
  reject: (error: unknown) => void;
  waiters: Set<Waiter>;
  batch?: Batch;
}
interface Batch {
  epoch: number;
  controller: AbortController;
  entries: Entry[];
}
const aborted = () => new DOMException('The people read was cancelled', 'AbortError');
const keyOf = (key: PersonKey) =>
  'id' in key ? `id:${key.id.toLowerCase()}` : `handle:${normaliseHandle(key.handle)}`;

/** One task's lookups share batches; each signal belongs only to its own waiter (ID2 D10). */
export class PeopleLoader {
  private entries = new Map<string, Entry>();
  private batches = new Set<Batch>();
  private timer: ReturnType<typeof setTimeout> | undefined;
  private epoch = 0;
  constructor(private api: PeopleApi) {}

  load(key: PersonKey, signal?: AbortSignal): Promise<Person | null> {
    if (signal?.aborted) return Promise.reject(aborted());
    const canonical =
      'id' in key ? { id: key.id.toLowerCase() } : { handle: normaliseHandle(key.handle) };
    const cacheKey = keyOf(canonical);
    let entry = this.entries.get(cacheKey);
    if (!entry) {
      let resolve!: Entry['resolve'], reject!: Entry['reject'];
      const promise = new Promise<Person | null>((yes, no) => {
        resolve = yes;
        reject = no;
      });
      entry = { key: canonical, promise, resolve, reject, waiters: new Set() };
      this.entries.set(cacheKey, entry);
      activeLoaders.add(this);
      this.schedule();
    }
    const current = entry;
    if (!signal) {
      current.waiters.add({ detach: () => undefined });
      return current.promise;
    }
    return new Promise<Person | null>((resolve, reject) => {
      const waiter: Waiter = {
        detach: () => {
          signal.removeEventListener('abort', onAbort);
        },
      };
      const onAbort = () => {
        waiter.detach();
        current.waiters.delete(waiter);
        reject(aborted());
        if (current.waiters.size === 0) {
          this.finish(current, undefined, aborted());
          const batch = current.batch;
          if (batch?.entries.every((entry) => entry.waiters.size === 0)) batch.controller.abort();
        }
      };
      current.waiters.add(waiter);
      signal.addEventListener('abort', onAbort, { once: true });
      void current.promise.then(
        (person) => {
          waiter.detach();
          resolve(person);
        },
        (error: unknown) => {
          waiter.detach();
          reject(
            error instanceof Error ? error : new Error('Could not load name', { cause: error }),
          );
        },
      );
    });
  }

  /** Retain live waiters, but never let a response from an older access epoch settle them. */
  invalidate(): void {
    this.epoch++;
    for (const batch of this.batches) batch.controller.abort();
    this.batches.clear();
    for (const entry of this.entries.values()) delete entry.batch;
    if (this.entries.size) this.schedule();
  }

  clear(): void {
    this.epoch++;
    if (this.timer !== undefined) clearTimeout(this.timer);
    this.timer = undefined;
    for (const batch of this.batches) batch.controller.abort();
    this.batches.clear();
    for (const entry of [...this.entries.values()]) this.finish(entry, undefined, aborted());
    activeLoaders.delete(this);
  }

  private schedule(): void {
    if (this.timer !== undefined) return;
    this.timer = setTimeout(() => {
      this.timer = undefined;
      this.flush();
    }, 0);
  }
  private flush(): void {
    const queued = [...this.entries.values()].filter(
      (entry) => !entry.batch && entry.waiters.size > 0,
    );
    for (let i = 0; i < queued.length; i += 100) {
      const batch: Batch = {
        epoch: this.epoch,
        controller: new AbortController(),
        entries: queued.slice(i, i + 100),
      };
      for (const entry of batch.entries) entry.batch = batch;
      this.batches.add(batch);
      void this.send(batch);
    }
  }
  private async send(batch: Batch): Promise<void> {
    try {
      const result = await batchGetPeople(
        this.api,
        batch.entries.map((entry) => entry.key),
        batch.controller.signal,
      );
      if (batch.epoch !== this.epoch) return;
      const { items } = unwrap(result);
      const byId = new Map(items.map((person) => [person.id.toLowerCase(), person]));
      const byHandle = new Map(items.map((person) => [normaliseHandle(person.handle), person]));
      for (const entry of batch.entries) {
        const person = 'id' in entry.key ? byId.get(entry.key.id) : byHandle.get(entry.key.handle);
        this.finish(entry, person ?? null);
      }
    } catch (error) {
      if (batch.epoch === this.epoch)
        for (const entry of batch.entries) this.finish(entry, undefined, error);
    } finally {
      this.batches.delete(batch);
    }
  }
  private finish(entry: Entry, person?: Person | null, error?: unknown): void {
    if (this.entries.get(keyOf(entry.key)) !== entry) return;
    this.entries.delete(keyOf(entry.key));
    for (const waiter of entry.waiters) waiter.detach();
    entry.waiters.clear();
    if (error !== undefined) entry.reject(error);
    else entry.resolve(person ?? null);
    if (this.entries.size === 0) activeLoaders.delete(this);
  }
}

let loaders = new WeakMap<PeopleApi, PeopleLoader>();
// Only unfinished work is strongly held; successful profiles live solely in the query cache.
const activeLoaders = new Set<PeopleLoader>();
registerClearHook(() => {
  for (const loader of activeLoaders) loader.clear();
  loaders = new WeakMap();
});
export function getPeopleLoader(api: PeopleApi): PeopleLoader {
  let loader = loaders.get(api);
  if (!loader) {
    loader = new PeopleLoader(api);
    loaders.set(api, loader);
  }
  return loader;
}
