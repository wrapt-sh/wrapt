import { useShortcut, type Scope } from './keyboard/hooks';

/**
 * The list an item was opened from ("2 / 5", previous and next), shared by every module with a
 * detail page. A snapshot of the displayed key order lives in `sessionStorage` under its own id
 * (inside the module's storage namespace), and the id travels in the URL (`?ctx=`), so Back and
 * reload keep it and two overlapping views never share one slot.
 */
export type ListContextLayout = 'board' | 'list';

export interface ListContext {
  keys: readonly string[];
  layout: ListContextLayout;
  label: string;
}

export interface ListContextPosition {
  /** One-based position of the open item. */
  position: number;
  total: number;
  prevKey: string | null;
  nextKey: string | null;
}

export const MAX_LIST_CONTEXTS = 20;
/** How long a peek's list stays claimable by the full page it leads to. */
export const PEEK_CONTEXT_TTL_MS = 10 * 60_000;

/** Where `key` sits in the snapshot, or null when it is not in it. */
export function listContextPosition(
  context: ListContext | null,
  key: string,
): ListContextPosition | null {
  const index = context ? context.keys.indexOf(key) : -1;
  if (!context || index < 0) return null;
  return {
    position: index + 1,
    total: context.keys.length,
    prevKey: context.keys[index - 1] ?? null,
    nextKey: context.keys[index + 1] ?? null,
  };
}

function newId(): string {
  return `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 8)}`;
}

function uniqueKeys(keys: readonly string[]): string[] {
  return [...new Set(keys)];
}

export interface ListContextStore {
  write: (context: ListContext) => string | null;
  read: (id: string | undefined) => ListContext | null;
  rememberPeek: (key: string, id: string, now?: number) => void;
  takePeek: (key: string, now?: number) => string | null;
}

/** The storage of one module's list contexts: keys are `wrapt.<namespace>.context.*`. */
export function createListContextStore(namespace: string): ListContextStore {
  const prefix = `wrapt.${namespace}.context.`;
  const indexKey = `${prefix}index`;
  const peekKey = `${prefix}peek`;

  const readIndex = (): string[] => {
    try {
      const parsed: unknown = JSON.parse(sessionStorage.getItem(indexKey) ?? '[]');
      return Array.isArray(parsed)
        ? parsed.filter((id): id is string => typeof id === 'string')
        : [];
    } catch {
      return [];
    }
  };

  /** Saves a snapshot and returns its id, or null when storage is unavailable. */
  const write = (context: ListContext): string | null => {
    try {
      const id = newId();
      const snapshot = { ...context, keys: uniqueKeys(context.keys) };
      sessionStorage.setItem(`${prefix}${id}`, JSON.stringify(snapshot));
      const ids = [...readIndex().filter((old) => old !== id), id];
      for (const old of ids.splice(0, Math.max(0, ids.length - MAX_LIST_CONTEXTS))) {
        sessionStorage.removeItem(`${prefix}${old}`);
      }
      sessionStorage.setItem(indexKey, JSON.stringify(ids));
      return id;
    } catch {
      return null;
    }
  };

  /** Reads a snapshot by id; missing, corrupt or malformed data reads as no context. */
  const read = (id: string | undefined): ListContext | null => {
    if (!id) return null;
    try {
      const raw = sessionStorage.getItem(`${prefix}${id}`);
      if (!raw) return null;
      const value: unknown = JSON.parse(raw);
      if (typeof value !== 'object' || value === null) return null;
      const { keys, layout, label } = value as Record<string, unknown>;
      if (
        !Array.isArray(keys) ||
        !keys.every((key) => typeof key === 'string') ||
        (layout !== 'board' && layout !== 'list') ||
        typeof label !== 'string'
      )
        return null;
      return { keys: uniqueKeys(keys), layout, label };
    } catch {
      return null;
    }
  };

  /**
   * Remembers the list an item was peeked from. The drawer's "Open full page" goes through the
   * shell's generic `/r/<ref>` link, which cannot carry `?ctx=`; the page claims this instead.
   */
  const rememberPeek = (key: string, id: string, now = Date.now()): void => {
    try {
      sessionStorage.setItem(peekKey, JSON.stringify({ key, id, at: now }));
    } catch {
      /* No storage: the page simply has no list context. */
    }
  };

  /** Claims (and clears) the list context remembered for `key`, if it is fresh and still holds it. */
  const takePeek = (key: string, now = Date.now()): string | null => {
    try {
      const raw = sessionStorage.getItem(peekKey);
      if (!raw) return null;
      const value: unknown = JSON.parse(raw);
      if (typeof value !== 'object' || value === null) return null;
      const { key: peeked, id, at } = value as Record<string, unknown>;
      if (peeked !== key) return null;
      sessionStorage.removeItem(peekKey);
      if (typeof id !== 'string' || typeof at !== 'number' || now - at > PEEK_CONTEXT_TTL_MS)
        return null;
      return listContextPosition(read(id), key) ? id : null;
    } catch {
      return null;
    }
  };

  return { write, read, rememberPeek, takePeek };
}

export interface UseListContextOptions {
  store: ListContextStore;
  /** The key of the open item, or several spellings of it (a deal key and its company key). */
  keys: string | readonly string[];
  ctxId: string | undefined;
  /** The route builder: opens `key` with the same snapshot (`navigate({ to, params, search })`). */
  goTo: (key: string, ctxId: string) => void;
  /** The page scope the J/K and arrow bindings belong to. */
  scope: Scope;
  /** Shortcut id prefix and group name, such as `tasks` and `Tasks`. */
  idPrefix: string;
  group: string;
  /** Singular noun for labels: "task" reads "Next task in list". */
  noun: string;
  bindKeys?: boolean;
  /** Extra gate for the bindings (focus not in a menu or a field). */
  canBind?: () => boolean;
}

/**
 * Position and previous/next for the open item in the list it came from. `position` is null (the
 * header hides "n / total" and disables the arrows) without a `ctx` or when the key is not in it.
 * Registers J/K and the arrow keys on `scope`.
 */
export function useListContext(options: UseListContextOptions) {
  const { store, ctxId, goTo, scope, idPrefix, group, noun, bindKeys = true, canBind } = options;
  const context = store.read(ctxId);
  const candidates = typeof options.keys === 'string' ? [options.keys] : options.keys;
  let found: ListContextPosition | null = null;
  for (const candidate of candidates) {
    found = listContextPosition(context, candidate);
    if (found) break;
  }
  const go = (target: string | null) => {
    if (!target || !ctxId) return;
    goTo(target, ctxId);
  };
  const goPrev = () => {
    go(found?.prevKey ?? null);
  };
  const goNext = () => {
    go(found?.nextKey ?? null);
  };
  const enabled = () => bindKeys && found !== null && (canBind?.() ?? true);
  const common = { scope, group, when: enabled } as const;
  useShortcut({
    ...common,
    id: `${idPrefix}.page-next`,
    keys: 'j',
    label: `Next ${noun} in list`,
    run: goNext,
  });
  useShortcut({
    ...common,
    id: `${idPrefix}.page-previous`,
    keys: 'k',
    label: `Previous ${noun} in list`,
    run: goPrev,
  });
  useShortcut({
    ...common,
    id: `${idPrefix}.page-down`,
    keys: 'down',
    label: `Next ${noun} in list (arrow)`,
    run: goNext,
  });
  useShortcut({
    ...common,
    id: `${idPrefix}.page-up`,
    keys: 'up',
    label: `Previous ${noun} in list (arrow)`,
    run: goPrev,
  });
  return {
    position: found?.position ?? null,
    total: found?.total ?? null,
    label: context?.label ?? null,
    prevKey: found?.prevKey ?? null,
    nextKey: found?.nextKey ?? null,
    goPrev,
    goNext,
  };
}
