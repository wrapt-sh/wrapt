/** Bounded LRU map and the user → group memory the server SDKs use (D9). */

export class LruMap<K, V> {
  readonly #max: number;
  readonly #map = new Map<K, V>();

  constructor(max: number) {
    if (!Number.isInteger(max) || max < 1) throw new Error('LruMap capacity must be >= 1');
    this.#max = max;
  }

  get size(): number {
    return this.#map.size;
  }

  has(key: K): boolean {
    return this.#map.has(key);
  }

  get(key: K): V | undefined {
    if (!this.#map.has(key)) return undefined;
    const v = this.#map.get(key) as V;
    this.#map.delete(key);
    this.#map.set(key, v);
    return v;
  }

  set(key: K, value: V): void {
    this.#map.delete(key);
    this.#map.set(key, value);
    if (this.#map.size > this.#max) {
      const oldest = this.#map.keys().next();
      if (!oldest.done) this.#map.delete(oldest.value);
    }
  }

  delete(key: K): boolean {
    return this.#map.delete(key);
  }

  clear(): void {
    this.#map.clear();
  }
}

export interface GroupLookup {
  groupId?: string;
  groups?: Record<string, string>;
}

export interface Identity {
  userId?: string | undefined;
  anonymousId?: string | undefined;
}

function identityKey(id: Identity): string | undefined {
  if (id.userId) return `u:${id.userId}`;
  if (id.anonymousId) return `a:${id.anonymousId}`;
  return undefined;
}

/** Remembers `user → {type: groupId}`; `groupId` is set from the `account` type only. */
export class GroupMemory {
  readonly #lru: LruMap<string, Record<string, string>>;

  constructor(max = 10_000) {
    this.#lru = new LruMap(max);
  }

  get size(): number {
    return this.#lru.size;
  }

  remember(id: Identity, type: string, groupId: string): void {
    const key = identityKey(id);
    if (!key) return;
    this.#lru.set(key, { ...this.#lru.get(key), [type]: groupId });
  }

  lookup(id: Identity): GroupLookup | undefined {
    const key = identityKey(id);
    if (!key) return undefined;
    const groups = this.#lru.get(key);
    if (!groups) return undefined;
    const out: GroupLookup = { groups: { ...groups } };
    if (groups.account !== undefined) out.groupId = groups.account;
    return out;
  }
}
