/**
 * The list a task was opened from ("2 / 5", previous and next). A snapshot of the displayed key
 * order lives in `sessionStorage` under its own id, and the id travels in the URL (`?ctx=`), so
 * Back and reload keep it and two overlapping views never share one slot.
 */
export type TaskContextLayout = 'board' | 'list';

export interface TaskContext {
  keys: readonly string[];
  layout: TaskContextLayout;
  label: string;
}

export interface TaskContextPosition {
  /** One-based position of the open task. */
  position: number;
  total: number;
  prevKey: string | null;
  nextKey: string | null;
}

const PREFIX = 'wrapt.tasks.context.';
const INDEX = `${PREFIX}index`;
export const MAX_TASK_CONTEXTS = 20;

function readIndex(): string[] {
  try {
    const parsed: unknown = JSON.parse(sessionStorage.getItem(INDEX) ?? '[]');
    return Array.isArray(parsed) ? parsed.filter((id): id is string => typeof id === 'string') : [];
  } catch {
    return [];
  }
}

function newId(): string {
  return `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 8)}`;
}

function uniqueKeys(keys: readonly string[]): string[] {
  return [...new Set(keys)];
}

/** Saves a snapshot and returns its id, or null when storage is unavailable. */
export function writeTaskContext(context: TaskContext): string | null {
  try {
    const id = newId();
    const snapshot = { ...context, keys: uniqueKeys(context.keys) };
    sessionStorage.setItem(`${PREFIX}${id}`, JSON.stringify(snapshot));
    const ids = [...readIndex().filter((old) => old !== id), id];
    for (const old of ids.splice(0, Math.max(0, ids.length - MAX_TASK_CONTEXTS))) {
      sessionStorage.removeItem(`${PREFIX}${old}`);
    }
    sessionStorage.setItem(INDEX, JSON.stringify(ids));
    return id;
  } catch {
    return null;
  }
}

/** Reads a snapshot by id; missing, corrupt or malformed data reads as no context. */
export function readTaskContext(id: string | undefined): TaskContext | null {
  if (!id) return null;
  try {
    const raw = sessionStorage.getItem(`${PREFIX}${id}`);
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
}

/** Where `key` sits in the snapshot, or null when it is not in it. */
export function taskContextPosition(
  context: TaskContext | null,
  key: string,
): TaskContextPosition | null {
  const index = context ? context.keys.indexOf(key) : -1;
  if (!context || index < 0) return null;
  return {
    position: index + 1,
    total: context.keys.length,
    prevKey: context.keys[index - 1] ?? null,
    nextKey: context.keys[index + 1] ?? null,
  };
}

const PEEK = `${PREFIX}peek`;
/** How long a peek's list stays claimable by the full page it leads to. */
export const PEEK_CONTEXT_TTL_MS = 10 * 60_000;

/**
 * Remembers the list a task was peeked from. The drawer's "Open full page" goes through the
 * shell's generic `/r/<ref>` link, which cannot carry `?ctx=`; the page claims this instead.
 */
export function rememberPeekContext(key: string, id: string, now = Date.now()): void {
  try {
    sessionStorage.setItem(PEEK, JSON.stringify({ key, id, at: now }));
  } catch {
    /* No storage: the page simply has no list context. */
  }
}

/** Claims (and clears) the list context remembered for `key`, if it is fresh and still holds it. */
export function takePeekContext(key: string, now = Date.now()): string | null {
  try {
    const raw = sessionStorage.getItem(PEEK);
    if (!raw) return null;
    const value: unknown = JSON.parse(raw);
    if (typeof value !== 'object' || value === null) return null;
    const { key: peeked, id, at } = value as Record<string, unknown>;
    if (peeked !== key) return null;
    sessionStorage.removeItem(PEEK);
    if (typeof id !== 'string' || typeof at !== 'number' || now - at > PEEK_CONTEXT_TTL_MS)
      return null;
    return taskContextPosition(readTaskContext(id), key) ? id : null;
  } catch {
    return null;
  }
}
