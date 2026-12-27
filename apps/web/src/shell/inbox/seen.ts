export interface SeenClock {
  now: () => number;
  setTimeout: typeof globalThis.setTimeout;
  clearTimeout: typeof globalThis.clearTimeout;
}
export interface SeenTracker {
  visible(key: string, id: string): void;
  hidden(key: string): void;
  opened(id: string): void;
  suppress(id: string): void;
  dispose(): void;
}
export interface SeenTrackerOptions {
  send: (ids: string[]) => void | Promise<void>;
  alreadySeen?: (id: string) => boolean;
  clock?: SeenClock;
}
/** Visibility is fed only for rows at least half visible; no DOM or query-cache dependency. */
export function createSeenTracker({
  send,
  alreadySeen = () => false,
  clock = {
    now: () => Date.now(),
    setTimeout: globalThis.setTimeout.bind(globalThis),
    clearTimeout: globalThis.clearTimeout.bind(globalThis),
  },
}: SeenTrackerOptions): SeenTracker {
  const visible = new Map<string, { id: string; since: number }>();
  const pending = new Set<string>(),
    seen = new Set<string>(),
    suppressed = new Set<string>();
  let lastBatch = clock.now(),
    timer: ReturnType<typeof setTimeout> | undefined,
    disposed = false;
  const isSeen = (id: string) => seen.has(id) || alreadySeen(id);
  const eligible = (id: string) => !isSeen(id) && !suppressed.has(id) && !pending.has(id);
  function schedule(): void {
    if (timer !== undefined) clock.clearTimeout(timer);
    timer = undefined;
    if (disposed) return;
    const now = clock.now();
    const due = [
      pending.size ? Math.max(now, lastBatch + 1000) : Infinity,
      ...[...visible.values()].filter((v) => eligible(v.id)).map((v) => v.since + 1000),
    ];
    const next = Math.min(...due);
    if (Number.isFinite(next)) timer = clock.setTimeout(tick, Math.max(0, next - now));
  }
  function tick(): void {
    timer = undefined;
    const now = clock.now();
    for (const v of visible.values())
      if (eligible(v.id) && now - v.since >= 1000) pending.add(v.id);
    for (const id of pending) if (isSeen(id) || suppressed.has(id)) pending.delete(id);
    if (pending.size && now - lastBatch >= 1000) {
      const ids = [...pending].slice(0, 200);
      for (const id of ids) {
        pending.delete(id);
        seen.add(id);
      }
      lastBatch = now;
      // The write queue owns errors/toasts. A failed callback permits a future visibility event to retry.
      try {
        void Promise.resolve(send(ids)).catch(() => {
          for (const id of ids) seen.delete(id);
        });
      } catch {
        for (const id of ids) seen.delete(id);
      }
    }
    schedule();
  }
  const tracker: SeenTracker = {
    visible(key, id) {
      if (disposed) return;
      const previous = visible.get(key);
      if (previous?.id === id) return;
      if (previous) tracker.hidden(key);
      visible.set(key, { id, since: clock.now() });
      schedule();
    },
    hidden(key) {
      const row = visible.get(key);
      visible.delete(key);
      if (row && ![...visible.values()].some((v) => v.id === row.id)) suppressed.delete(row.id);
      schedule();
    },
    opened(id) {
      if (disposed) return;
      suppressed.delete(id);
      if (!isSeen(id)) pending.add(id);
      schedule();
    },
    suppress(id) {
      pending.delete(id);
      seen.delete(id);
      if ([...visible.values()].some((v) => v.id === id)) suppressed.add(id);
      schedule();
    },
    dispose() {
      disposed = true;
      if (timer !== undefined) clock.clearTimeout(timer);
      timer = undefined;
      visible.clear();
      pending.clear();
      seen.clear();
      suppressed.clear();
    },
  };
  return tracker;
}
