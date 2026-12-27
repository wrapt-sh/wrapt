import { describe, expect, it } from 'vitest';
import { createFakeOfflineStore, MAX_AGE_MS, MAX_BOARDS } from './offline-store';

/* The offline store over the in-memory fake (BD7b C4): the operations the board session relies on. */

const user = 'user-a';
const bytes = (...values: number[]): Uint8Array => Uint8Array.from(values);
const DAY = 24 * 60 * 60 * 1000;

describe('offline store', () => {
  it('appends and reads a board oldest first, per user', async () => {
    const { store } = createFakeOfflineStore();
    await store.append('b1', user, 's1', bytes(1), 10);
    await store.append('b1', user, 's1', bytes(2), 11);
    await store.append('b1', 'user-b', 's1', bytes(3), 12);
    await store.append('b2', user, 's1', bytes(4), 13);
    const records = await store.readBoard('b1', user);
    expect(records.map((r) => [...r.bytes])).toEqual([[1], [2]]);
    expect(records[0]?.key).toBeLessThan(records[1]?.key ?? 0);
  });

  it('compaction deletes only the keys it read: a record appended meanwhile survives', async () => {
    const { store } = createFakeOfflineStore();
    await store.append('b1', user, 's1', bytes(1), 10);
    await store.append('b1', user, 's1', bytes(2), 11);
    const read = await store.readBoard('b1', user);
    // Another tab appends after the read and before the compaction commits.
    await store.append('b1', user, 's2', bytes(9), 12);
    await store.replaceBoard(
      'b1',
      user,
      's1',
      read.map((r) => r.key),
      bytes(1, 2),
      13,
    );
    const after = await store.readBoard('b1', user);
    expect(after.map((r) => [...r.bytes])).toEqual([[9], [1, 2]]);
  });

  it('deleteBoard removes one board only', async () => {
    const { store } = createFakeOfflineStore();
    await store.append('b1', user, 's', bytes(1), 1);
    await store.append('b2', user, 's', bytes(2), 1);
    await store.deleteBoard('b1');
    expect(await store.readBoard('b1', user)).toEqual([]);
    expect(await store.readBoard('b2', user)).toHaveLength(1);
  });

  it('trims boards untouched for 30 days and keeps the 20 most recent', async () => {
    const { store } = createFakeOfflineStore();
    const now = 100 * DAY;
    await store.append('old', user, 's', bytes(1), now - MAX_AGE_MS - 1);
    await store.append('edge', user, 's', bytes(1), now - MAX_AGE_MS);
    // 22 recent boards: the two least recent beyond the cap go.
    for (let i = 0; i < MAX_BOARDS + 2; i += 1) {
      await store.append(`r${String(i)}`, user, 's', bytes(1), now - i * 1000);
    }
    await store.trim(user, now);
    expect(await store.readBoard('old', user)).toEqual([]);
    // `edge` is exactly 30 days old: kept by age, but it is beyond the cap of the newest 20.
    expect(await store.readBoard('edge', user)).toEqual([]);
    expect(await store.readBoard('r0', user)).toHaveLength(1);
    expect(await store.readBoard(`r${String(MAX_BOARDS - 1)}`, user)).toHaveLength(1);
    expect(await store.readBoard(`r${String(MAX_BOARDS)}`, user)).toEqual([]);
    expect(await store.readBoard(`r${String(MAX_BOARDS + 1)}`, user)).toEqual([]);
  });

  it('keeps another user rows out of the trim and the read', async () => {
    const { store } = createFakeOfflineStore();
    await store.append('b1', 'user-b', 's', bytes(1), 0);
    await store.trim(user, 100 * DAY);
    expect(await store.readBoard('b1', 'user-b')).toHaveLength(1);
    expect(await store.readBoard('b1', user)).toEqual([]);
  });

  it('deleteAll empties the database, closes the store, and later writes are ignored', async () => {
    const { store, backend } = createFakeOfflineStore();
    await store.append('b1', user, 's', bytes(1), 1);
    await store.deleteAll();
    expect(backend.destroyed).toBe(true);
    expect(store.closed).toBe(true);
    await store.append('b1', user, 's', bytes(2), 2);
    expect(backend.dump()).toEqual([]);
    expect(await store.readBoard('b1', user)).toEqual([]);
  });

  it('close ignores later writes and keeps what was stored', async () => {
    const { store, backend } = createFakeOfflineStore();
    await store.append('b1', user, 's', bytes(1), 1);
    store.close();
    await store.append('b1', user, 's', bytes(2), 2);
    expect(backend.dump()).toHaveLength(1);
  });

  it('a failed write sets lastWriteOk false, never throws, and the next success sets it back', async () => {
    const { store, backend } = createFakeOfflineStore();
    let notified = 0;
    store.subscribe(() => {
      notified += 1;
    });
    expect(store.status()).toEqual({ available: true, lastWriteOk: true });
    backend.failWrites(1);
    await expect(store.append('b1', user, 's', bytes(1), 1)).resolves.toBe(false);
    expect(store.status()).toEqual({ available: true, lastWriteOk: false });
    await store.append('b1', user, 's', bytes(2), 2);
    expect(store.status().lastWriteOk).toBe(true);
    expect(notified).toBe(2);
  });

  it('an open that fails leaves the store unavailable and every operation harmless', async () => {
    const { store, backend } = createFakeOfflineStore();
    backend.failOpen();
    await expect(store.append('b1', user, 's', bytes(1), 1)).resolves.toBe(false);
    expect(store.status()).toEqual({ available: false, lastWriteOk: false });
    expect(await store.readBoard('b1', user)).toEqual([]);
    await expect(store.trim(user, 1)).resolves.toBeUndefined();
  });

  it('the status object is stable until something changes', async () => {
    const { store } = createFakeOfflineStore();
    const first = store.status();
    await store.append('b1', user, 's', bytes(1), 1);
    expect(store.status()).toBe(first);
  });
});
