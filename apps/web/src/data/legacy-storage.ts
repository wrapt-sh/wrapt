// One-release shim (ADR-0113 and ADR-0124, "Browser storage"): the browser keys moved from
// `harness.*` to `workplace.*` and then to `wrapt.*`. Copy each old key to the new name once, then
// delete it, so nobody loses the theme, shortcuts, drafts or recent items. Remove this file one
// release after the rename (WR3).

const NEW_PREFIX = 'wrapt.';
// legacy (ADR-0124): removed in WR3. Newest generation first: when a key exists under both old
// prefixes, the `workplace.` value is the one that gets copied.
const OLD_PREFIXES = ['workplace.', 'harness.'];

function migrateOne(storage: Storage): void {
  try {
    const oldKeys: string[] = [];
    for (let i = 0; i < storage.length; i += 1) {
      const key = storage.key(i);
      if (key !== null && OLD_PREFIXES.some((prefix) => key.startsWith(prefix))) oldKeys.push(key);
    }
    // `workplace.*` before `harness.*`, so the newer of two old values is copied first and the
    // older one finds the new key taken.
    const rank = (key: string): number => OLD_PREFIXES.findIndex((p) => key.startsWith(p));
    oldKeys.sort((a, b) => rank(a) - rank(b));
    for (const oldKey of oldKeys) {
      const prefix = OLD_PREFIXES[rank(oldKey)] ?? '';
      const newKey = NEW_PREFIX + oldKey.slice(prefix.length);
      const value = storage.getItem(oldKey);
      // The new key wins when it exists.
      if (value !== null && storage.getItem(newKey) === null) storage.setItem(newKey, value);
      storage.removeItem(oldKey);
    }
  } catch {
    // Blocked or full storage: nothing to migrate here.
  }
}

function defaultStorages(): Storage[] {
  const found: Storage[] = [];
  try {
    found.push(localStorage);
  } catch {
    // Accessing the storage can throw when site data is blocked.
  }
  try {
    found.push(sessionStorage);
  } catch {
    // Same as above.
  }
  return found;
}

/**
 * Moves `workplace.*` and `harness.*` keys to `wrapt.*` in local and session storage. Safe to call
 * twice.
 */
export function migrateLegacyStorage(storages: Storage[] = defaultStorages()): void {
  for (const storage of storages) migrateOne(storage);
}
