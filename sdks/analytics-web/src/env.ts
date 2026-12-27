/** Injectable environment: everything the tracker touches in the browser (tests replace it). */

export interface BeaconFn {
  (url: string, data: string): boolean;
}

export interface Env {
  win: Window & typeof globalThis;
  fetch: typeof fetch;
  /** `undefined` when the browser has no `sendBeacon`. */
  sendBeacon: BeaconFn | undefined;
  now: () => number;
  random: () => number;
  setTimeout: (fn: () => void, ms: number) => unknown;
  clearTimeout: (id: unknown) => void;
  subtle: SubtleCrypto | undefined;
  console: Pick<Console, 'debug' | 'warn'>;
  /** Inject `<script src=…/a.js>` and `/f.js` when enabled (the IIFE build; ESM users call `use`). */
  loadModules: boolean;
  /** Returns the local storage or `undefined` when it is blocked. */
  storage: () => Storage | undefined;
}

export function resolveEnv(partial: Partial<Env> = {}): Env {
  const win = partial.win || (globalThis as unknown as Window & typeof globalThis);
  return {
    win,
    fetch: partial.fetch || ((...a) => globalThis.fetch(...a)),
    sendBeacon:
      'sendBeacon' in partial
        ? partial.sendBeacon
        : typeof win.navigator.sendBeacon === 'function'
          ? (url, data) => win.navigator.sendBeacon(url, data)
          : undefined,
    now: partial.now || (() => Date.now()),
    random: partial.random || (() => Math.random()),
    setTimeout: partial.setTimeout || ((fn, ms) => globalThis.setTimeout(fn, ms)),
    clearTimeout:
      partial.clearTimeout ||
      ((id) => {
        globalThis.clearTimeout(id as ReturnType<typeof setTimeout>);
      }),
    subtle:
      'subtle' in partial ? partial.subtle : (globalThis.crypto as Crypto | undefined)?.subtle,
    console: partial.console || globalThis.console,
    loadModules: partial.loadModules ?? true,
    storage:
      partial.storage ||
      (() => {
        try {
          return win.localStorage;
        } catch {
          return undefined;
        }
      }),
  };
}
