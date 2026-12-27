/**
 * Fast timers for the collaboration tests. The provider and the navigation guard read the global
 * `setTimeout` at call time, so wrapping it makes every delay run `SCALE` times faster (the 5 s
 * "offline" rule takes 0.5 s). Reconnect backoff and the 25 ms batch window can also be held, to
 * keep a socket down or a keystroke unsent for as long as a test needs.
 */
export const SCALE = 10;

interface Held {
  callback: () => void;
  cancelled: boolean;
}

export interface FastTimers {
  /** Backoff delays wait until `releaseReconnect`. */
  holdReconnect(): void;
  releaseReconnect(): void;
  /** The 25 ms batch window never ends. */
  holdBatch(): void;
  restore(): void;
}

// The provider's delays: 25 ms batches, 150 ms awareness, 5 s offline (exactly), backoff 500 ms
// doubling to 30 s with +-20 % jitter, 10 s stable, 60 s idle close.
const isBatch = (ms: number | undefined): boolean => ms === 25;
const isBackoff = (ms: number | undefined): boolean =>
  ms !== undefined && ms >= 400 && ms <= 36_000 && ms !== 5000;

export function installFastTimers(): FastTimers {
  const original = { set: globalThis.setTimeout, clear: globalThis.clearTimeout };
  let reconnectHeld = false;
  let batchHeld = false;
  const held = new Set<Held>();
  const wrappedSet = ((callback: () => void, ms?: number, ...rest: unknown[]) => {
    // Only the provider's own timers (no extra arguments) are held; undici and others pass some.
    if (rest.length === 0 && ((reconnectHeld && isBackoff(ms)) || (batchHeld && isBatch(ms)))) {
      const entry: Held = { callback, cancelled: false };
      if (isBackoff(ms)) held.add(entry);
      return entry;
    }
    return original.set(callback, ms === undefined ? ms : ms / SCALE, ...rest);
  }) as unknown as typeof setTimeout;
  const wrappedClear = ((handle?: unknown) => {
    if (typeof handle === 'object' && handle !== null && 'cancelled' in handle) {
      (handle as Held).cancelled = true;
      held.delete(handle as Held);
      return;
    }
    original.clear(handle as ReturnType<typeof setTimeout>);
  }) as typeof clearTimeout;
  globalThis.setTimeout = wrappedSet;
  globalThis.clearTimeout = wrappedClear;
  const release = (): void => {
    reconnectHeld = false;
    for (const entry of [...held]) {
      held.delete(entry);
      if (!entry.cancelled) original.set(entry.callback, 10);
    }
  };
  return {
    holdReconnect() {
      reconnectHeld = true;
    },
    releaseReconnect: release,
    holdBatch() {
      batchHeld = true;
    },
    restore() {
      release();
      batchHeld = false;
      globalThis.setTimeout = original.set;
      globalThis.clearTimeout = original.clear;
    },
  };
}

/** Closes the tab's collaboration client, so the next test starts with a new one. */
export function closeTabCollab(): void {
  const key = Symbol.for('wrapt.notes.collab-client');
  const holder = globalThis as unknown as Record<symbol, { close(): void } | undefined>;
  holder[key]?.close();
  holder[key] = undefined;
}
