import { createTracker as create } from './tracker.ts';
import type { Env } from './env.ts';
import type { Hx } from './types.ts';

/** ESM entry: modules are not injected (`hx.use()` them yourself), unless `loadModules: true`. */
export function createTracker(env: Partial<Env> = {}): Hx {
  return create({ loadModules: false, ...env });
}

export type {
  Hx,
  InitOptions,
  ConsentOptions,
  WebModule,
  WebModuleHost,
  SendInput,
} from './types.ts';
export type { Env } from './env.ts';
export type { Policy } from './policy.ts';
export { VERSION, LIBRARY_NAME } from './version.ts';
