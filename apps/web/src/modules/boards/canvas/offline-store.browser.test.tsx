import { afterEach, describe, expect, it } from 'vitest';
import { OFFLINE_DB, wipeOfflineDatabase } from '../offline-db';
import { createIdbOfflineStore, type OfflineStore } from './offline-store';

/*
 * The offline store over real IndexedDB in Chromium (BD7b C4): the same operations as the fake,
 * the log surviving a new connection, a failing `indexedDB.open` leaving the store unavailable.
 */

const user = 'user-a';
const bytes = (...values: number[]): Uint8Array => Uint8Array.from(values);
const stores: OfflineStore[] = [];
const fresh = (): OfflineStore => {
  const store = createIdbOfflineStore();
  stores.push(store);
  return store;
};

afterEach(async () => {
  for (const store of stores.splice(0)) store.close();
  await wipeOfflineDatabase();
});

describe('offline store on IndexedDB', () => {
  it('appends, reads oldest first and survives a new connection', async () => {
    const first = fresh();
    await first.append('b1', user, 's1', bytes(1), 10);
    await first.append('b1', user, 's1', bytes(2, 3), 11);
    await first.append('b1', 'user-b', 's1', bytes(9), 12);
    first.close();
    const second = fresh();
    const records = await second.readBoard('b1', user);
    expect(records.map((r) => [...r.bytes])).toEqual([[1], [2, 3]]);
    expect(second.status().available).toBe(true);
  });

  it('compaction deletes only the keys it read', async () => {
    const store = fresh();
    await store.append('b1', user, 's1', bytes(1), 10);
    await store.append('b1', user, 's1', bytes(2), 11);
    const read = await store.readBoard('b1', user);
    await store.append('b1', user, 's2', bytes(9), 12);
    await store.replaceBoard(
      'b1',
      user,
      's1',
      read.map((r) => r.key),
      bytes(1, 2),
      13,
    );
    expect((await store.readBoard('b1', user)).map((r) => [...r.bytes])).toEqual([[9], [1, 2]]);
  });

  it('deleteBoard and trim', async () => {
    const store = fresh();
    const day = 24 * 60 * 60 * 1000;
    await store.append('keep', user, 's', bytes(1), 100 * day);
    await store.append('old', user, 's', bytes(1), 0);
    await store.append('gone', user, 's', bytes(1), 100 * day);
    await store.deleteBoard('gone');
    await store.trim(user, 100 * day);
    expect(await store.readBoard('keep', user)).toHaveLength(1);
    expect(await store.readBoard('old', user)).toEqual([]);
    expect(await store.readBoard('gone', user)).toEqual([]);
  });

  it('deleteAll deletes the database and closes the store to writes', async () => {
    const store = fresh();
    await store.append('b1', user, 's', bytes(1), 1);
    await store.deleteAll();
    await store.append('b1', user, 's', bytes(2), 2);
    const reopened = fresh();
    expect(await reopened.readBoard('b1', user)).toEqual([]);
  });

  it('wipeOfflineDatabase, the sign-out cleanup, deletes what a closed page left behind', async () => {
    const before = fresh();
    await before.append('b1', user, 's', bytes(1), 1);
    before.close();
    await wipeOfflineDatabase();
    const databases = await indexedDB.databases();
    expect(databases.some((d) => d.name === OFFLINE_DB)).toBe(false);
  });

  it('an indexedDB.open that throws leaves the store unavailable and does not throw', async () => {
    const original = indexedDB.open.bind(indexedDB);
    indexedDB.open = () => {
      throw new Error('SecurityError');
    };
    try {
      const store = fresh();
      await expect(store.append('b1', user, 's', bytes(1), 1)).resolves.toBe(false);
      expect(store.status()).toEqual({ available: false, lastWriteOk: false });
      expect(await store.readBoard('b1', user)).toEqual([]);
    } finally {
      indexedDB.open = original;
    }
  });
});
