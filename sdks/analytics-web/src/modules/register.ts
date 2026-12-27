import type { Hx, WebModule } from '../types.ts';

interface HxGlobal {
  hx?: Hx;
  hxq?: unknown[] | { push(call: unknown): number };
}

/** Registers a module with `window.hx`, or queues it on `window.hxq` when the tracker is not there yet. */
export function registerModule(module: WebModule, win: HxGlobal = globalThis as HxGlobal): void {
  if (win.hx) {
    win.hx.use(module);
    return;
  }
  const q = win.hxq ?? [];
  win.hxq = q;
  q.push(['use', module]);
}
