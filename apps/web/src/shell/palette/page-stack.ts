/**
 * The sub-page stack of the command palette (ADR-0026 "Command palette"). Plain TypeScript.
 *
 * Invariants (each has a test in page-stack.test.ts and the randomized one in
 * page-stack.random.test.ts):
 *
 *  I1. Every `children(ctx)` call goes through `read`, which turns a synchronous array, a
 *      synchronous throw, a promise and a rejection into page state. A promise always gets a
 *      rejection handler. A page may switch between array and promise results at any time.
 *  I2. A load is tagged with its page and the page's generation and applies only while that page
 *      is still in the stack and the generation is current. Popping or truncating a page aborts
 *      it and bumps the generation. `read` invalidates the previous load BEFORE calling children,
 *      so a loader that throws synchronously still cancels the earlier request.
 *  I3. `refresh` revalidates from the root level by level: the parent of level k must exist in
 *      level k-1's NEW items (the live roots for level 0), be offered and still have `children`.
 *      Each level is re-read; a promise marks that page and every page above it stale until it
 *      settles, then revalidation continues above it. The first level that fails truncates the
 *      stack there ("No longer available"); a level that fails to load drops the pages above it.
 *      `children` is never called for a level whose ancestors failed.
 *      `retry(key)` is one such pass: it marks the top page (only when `key` is its key) for
 *      reload and revalidates from level 0 sync-only, so the synchronous ancestors are read
 *      again, settled asynchronous ones are kept, and the top page is read once because it is
 *      marked. A cut there ends in 'none' without calling the top page's loader.
 *  I4. `resolve` walks the whole path: every ancestor must exist in its parent's current items
 *      (or the roots) and be offered now; every page on the path must be ready and not stale; the
 *      leaf must exist in the top page's items and be offered. It returns the leaf object from the
 *      latest items, never a copy from an older load. With `at` (the key of the page the row was
 *      rendered on, null for the root list) it is unavailable when that page is gone (cut or
 *      popped) and pending when another page opened above it since, so an id that exists at two
 *      levels cannot run the wrong command after a cut.
 *  I5. `children` is called only by `push`, `refresh` and `retry`: on push, on refresh
 *      (a registration or context change, and, for synchronous levels only, a host re-render and
 *      every activation, which re-reads the synchronous levels before it resolves the row) and
 *      on retry (once per Retry, by the pass above, including a Retry queued behind a level
 *      that was reloading: it is read once when that level settles).
 *  I6. A load that is pending above a level that is being re-read is cancelled (its generation
 *      moves on); the page is marked stale and read again when the level below settles.
 *      A page above a stale level is stale. A page that is not ready is never left stale once the
 *      level below has settled.
 *  I7. A loader gets an AbortSignal that is aborted when its page is popped, cut, disposed,
 *      replaced by a newer read or cancelled by I6; the page keeps its controller until then,
 *      whether it is pending, settled, failed or was synchronous. Published pages carry only the public fields of `Page`.
 */
import type { Command, CommandContext } from '../sdk/manifest';

export type PageState =
  | { status: 'loading' }
  | { status: 'ready'; items: readonly Command[] }
  | { status: 'error'; message: string };

export interface Page {
  /** Unique per push. */
  readonly key: number;
  /** Ids from the root to this page's parent command. */
  readonly path: readonly string[];
  /** The parent command as last resolved (its title and placeholder label the page). */
  readonly command: Command;
  readonly state: PageState;
  /** The page, or a page below it, is reloading: its items may be out of date. */
  readonly stale: boolean;
  readonly returnQuery: string;
  readonly returnActive: string | null;
}

export type Resolution =
  { ok: true; command: Command } | { ok: false; reason: 'unavailable' | 'pending' };

/** Where the stack reads the live world from. */
export interface PageStackSource {
  /** The live root commands. */
  roots: () => readonly Command[];
  ctx: () => CommandContext;
  offered: (command: Command) => boolean;
}

export interface PageStackOptions extends PageStackSource {
  /** The pages changed; `pages` is the new immutable snapshot. */
  onChange: (pages: readonly Page[]) => void;
  /** Pages were cut off because a command on their path is gone or no longer offered. */
  onUnavailable: () => void;
}

export interface PageStack {
  pages: () => readonly Page[];
  push: (commandId: string, returnQuery: string, returnActive: string | null) => Resolution;
  pop: () => void;
  /** `syncOnly`: re-read only the levels whose last result was an array (a host re-rendered). */
  refresh: (syncOnly: boolean) => void;
  /**
   * Reads the top page again, once, when `key` is the key of the top page (the page the Retry
   * row was drawn on). Another key, no page, or a stack cut by the revalidation it runs gives
   * 'none'; when a level below is reloading the read is queued and runs once that level
   * settles ('queued').
   */
  retry: (key: number) => 'started' | 'queued' | 'none';
  /** `at`: the key of the page the row was rendered on (null: the root list). */
  resolve: (commandId: string, at?: number | null) => Resolution;
  /** Replaces the source (a component keeps it current in a layout effect). */
  bind: (source: PageStackSource) => void;
  /** Cancels every load and empties the stack. */
  dispose: () => void;
}

const FAILED = 'The command failed';

/** The text of a failure. Never throws: a hostile `message` getter gives the generic text. */
export function errorText(error: unknown): string {
  try {
    if (error instanceof Error) {
      const message: unknown = error.message;
      if (typeof message === 'string' && message !== '') return message;
    }
  } catch {
    // fall through
  }
  return FAILED;
}

interface Slot {
  key: number;
  path: readonly string[];
  command: Command;
  state: PageState;
  stale: boolean;
  returnQuery: string;
  returnActive: string | null;
  gen: number;
  abort: AbortController | null;
  pending: boolean;
  /** The last result was an array. */
  wasSync: boolean;
  /** Set while a load is pending: revalidate the levels above when it settles. */
  after: { syncOnly: boolean } | null;
  /** Read again when the level below settles (its load was cancelled, or a Retry is queued). */
  reload: boolean;
}

export function createPageStack(initial: PageStackOptions): PageStack {
  let options = initial;
  const slots: Slot[] = [];
  let snapshot: readonly Page[] = [];
  let nextKey = 0;

  const commit = () => {
    snapshot = slots.map((slot) => ({
      key: slot.key,
      path: slot.path,
      command: slot.command,
      state: slot.state,
      stale: slot.stale,
      returnQuery: slot.returnQuery,
      returnActive: slot.returnActive,
    }));
    options.onChange(snapshot);
  };

  const finish = (cut: boolean) => {
    commit();
    if (cut) options.onUnavailable();
  };

  /**
   * I2: whatever the page was loading is dead from here on. The controller lives until the page
   * is dropped or read again (also after the load settled), so I7 holds for every page.
   */
  const invalidate = (slot: Slot) => {
    slot.gen += 1;
    slot.pending = false;
    slot.after = null;
    slot.abort?.abort();
    slot.abort = null;
  };
  const drop = (from: number) => {
    for (const slot of slots.splice(from)) invalidate(slot);
  };
  const items = (slot: Slot | undefined): readonly Command[] =>
    slot?.state.status === 'ready' ? slot.state.items : [];
  const failWith = (slot: Slot, cause: unknown) => {
    slot.pending = false;
    slot.stale = false;
    slot.state = { status: 'error', message: errorText(cause) };
    drop(slots.indexOf(slot) + 1);
  };
  /** A finished load: a list is the page's items, anything else is its error. */
  const apply = (slot: Slot, value: unknown) => {
    if (!Array.isArray(value)) {
      failWith(slot, new Error('The command returned no list'));
      return;
    }
    slot.pending = false;
    slot.stale = false;
    slot.state = { status: 'ready', items: value as readonly Command[] };
  };

  /** I1 and I5: the only place `children` is called. Returns whether the result is pending. */
  const read = (slot: Slot, parent: Command): boolean => {
    invalidate(slot);
    slot.reload = false;
    const gen = slot.gen;
    const abort = new AbortController();
    slot.abort = abort;
    let result: unknown;
    try {
      result = parent.children?.(options.ctx(), { signal: abort.signal });
    } catch (cause) {
      slot.wasSync = true;
      failWith(slot, cause);
      return false;
    }
    if (Array.isArray(result)) {
      slot.wasSync = true;
      apply(slot, result);
      return false;
    }
    slot.wasSync = false;
    slot.pending = true;
    slot.stale = true;
    if (slot.state.status === 'error') slot.state = { status: 'loading' };
    const current = () => gen === slot.gen && slots.includes(slot);
    Promise.resolve(result).then(
      (value) => {
        if (!current()) return;
        apply(slot, value);
        const after = slot.after;
        slot.after = null;
        finish(revalidate(slots.indexOf(slot) + 1, after?.syncOnly ?? true));
      },
      (cause: unknown) => {
        if (!current()) return;
        failWith(slot, cause);
        commit();
      },
    );
    return true;
  };

  /** I3. Returns true when the stack was cut because a command is gone. */
  const revalidate = (from: number, syncOnly: boolean): boolean => {
    let level: readonly Command[] = from === 0 ? options.roots() : items(slots[from - 1]);
    for (let i = from; i < slots.length; i++) {
      const slot = slots[i];
      if (!slot) break;
      const parent = level.find((c) => c.id === slot.path[i]);
      if (!parent?.children || !options.offered(parent)) {
        drop(i);
        return true;
      }
      slot.command = parent;
      let pending: boolean;
      if (slot.pending && syncOnly && !slot.reload) {
        pending = true;
      } else if (!syncOnly || slot.wasSync || slot.reload) {
        pending = read(slot, parent);
        // Guard only: a failure keeps this slot (it cuts what is above, handled below), so this
        // fires only if a re-entrant `children` changed the stack itself.
        if (slots[i] !== slot) return false;
      } else {
        pending = false;
        slot.stale = false;
        if (slot.state.status !== 'ready') {
          drop(i + 1);
          return false;
        }
      }
      if (pending) {
        slot.after = { syncOnly: syncOnly && (slot.after?.syncOnly ?? true) };
        for (const above of slots.slice(i + 1)) {
          // I6: what is loading above is out of date; read it again when this level settles.
          if (above.pending) {
            invalidate(above);
            above.reload = true;
          }
          above.stale = true;
        }
        return false;
      }
      if (slot.state.status !== 'ready') return false;
      level = items(slot);
    }
    return false;
  };

  const resolve = (commandId: string, at?: number | null): Resolution => {
    if (at !== undefined) {
      const index = at === null ? -1 : slots.findIndex((slot) => slot.key === at);
      if (at !== null && index < 0) return { ok: false, reason: 'unavailable' }; // cut or popped
      if (index !== slots.length - 1) return { ok: false, reason: 'pending' }; // a page opened since
    }
    let level: readonly Command[] = options.roots();
    for (const slot of slots) {
      const index = slots.indexOf(slot);
      const parent = level.find((c) => c.id === slot.path[index]);
      if (!parent?.children || !options.offered(parent) || slot.state.status === 'error') {
        return { ok: false, reason: 'unavailable' };
      }
      if (slot.state.status !== 'ready' || slot.stale) return { ok: false, reason: 'pending' };
      level = slot.state.items;
    }
    const leaf = level.find((c) => c.id === commandId);
    return leaf && options.offered(leaf)
      ? { ok: true, command: leaf }
      : { ok: false, reason: 'unavailable' };
  };

  return {
    pages: () => snapshot,
    resolve,
    push(commandId, returnQuery, returnActive) {
      const found = resolve(commandId);
      if (!found.ok || !found.command.children) {
        return found.ok ? { ok: false, reason: 'unavailable' } : found;
      }
      const slot: Slot = {
        key: nextKey++,
        path: [...(slots.at(-1)?.path ?? []), commandId],
        command: found.command,
        state: { status: 'loading' },
        stale: false,
        returnQuery,
        returnActive,
        gen: 0,
        abort: null,
        pending: false,
        wasSync: true,
        after: null,
        reload: false,
      };
      slots.push(slot);
      read(slot, found.command);
      commit();
      return found;
    },
    pop() {
      if (slots.length === 0) return;
      drop(slots.length - 1);
      commit();
    },
    refresh(syncOnly) {
      if (slots.length === 0) return;
      finish(revalidate(0, syncOnly));
    },
    retry(key) {
      const top = slots.at(-1);
      if (!top || top.key !== key) return 'none';
      // One pass (I3): the top page is marked, then the synchronous levels are re-read from the
      // root, so the page is read exactly once, by the walk, and never twice. (`refresh(true)`
      // followed by `retry()` read a synchronously failed page twice.)
      top.reload = true;
      finish(revalidate(0, true));
      if (!slots.includes(top)) return 'none'; // cut: an ancestor is gone, not offered or failed
      const below = slots.at(-2);
      return below && (below.state.status !== 'ready' || below.stale) ? 'queued' : 'started';
    },
    bind(source) {
      options = { ...options, ...source };
    },
    dispose() {
      drop(0);
      snapshot = [];
    },
  };
}
