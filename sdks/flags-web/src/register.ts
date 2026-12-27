import type { Hx, WebModule } from '@wrapt/analytics-web';

interface HxGlobal {
  hx?: Hx & { flags?: unknown };
  hxq?: unknown[] | { push(call: unknown): number };
}

/**
 * Registers the module with `window.hx`, or queues it on `window.hxq` when the tracker is not
 * there yet. A page that already has `hx.flags` (the combined `sx.js` plus `x.js`) keeps the first.
 */
export function registerModule(module: WebModule, win: HxGlobal = globalThis as HxGlobal): void {
  if (win.hx) {
    if (win.hx.flags === undefined) win.hx.use(module);
    return;
  }
  const q = win.hxq ?? [];
  win.hxq = q;
  q.push(['use', module]);
}
