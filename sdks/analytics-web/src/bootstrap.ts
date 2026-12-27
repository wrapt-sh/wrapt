/** The IIFE entry logic: `window.hx`, the `hxq` stub replay and `data-*` auto-init (D4, D7). */

import { createTracker } from './tracker.ts';
import type { Env } from './env.ts';
import type { Hx, InitOptions } from './types.ts';

type Call = [string, ...unknown[]];

export interface HxWindow {
  hx?: Hx;
  hxq?: Call[] | { push(call: Call): number };
}

const METHODS = [
  'init',
  'track',
  'page',
  'identify',
  'group',
  'consent',
  'reset',
  'debug',
  'use',
  'flush',
];

export function installGlobal(env: Partial<Env> = {}, script?: Element | null): Hx {
  const hx = createTracker(env);
  const win = (env.win || globalThis) as unknown as HxWindow;
  const apply = (call: Call): void => {
    const [method, ...args] = call;
    if (typeof method === 'string' && METHODS.includes(method)) {
      (hx as unknown as Record<string, (...a: unknown[]) => unknown>)[method]?.(...args);
    }
  };

  const key = script?.getAttribute('data-key');
  if (key) {
    const opts: InitOptions = { key };
    const mode = script?.getAttribute('data-mode');
    if (mode === 'web' || mode === 'app') opts.mode = mode;
    const apiHost = script?.getAttribute('data-api-host');
    if (apiHost) opts.apiHost = apiHost;
    hx.init(opts);
  }

  const queued: Call[] = Array.isArray(win.hxq) ? [...(win.hxq as Call[])] : [];
  win.hx = hx;
  win.hxq = {
    push(call: Call): number {
      apply(call);
      return 1;
    },
  };
  for (const c of queued) apply(c);
  return hx;
}
