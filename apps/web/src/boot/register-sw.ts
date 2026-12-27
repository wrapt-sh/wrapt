/** What `registerServiceWorker` reads; tests pass fakes, the app passes nothing. */
export interface RegisterDeps {
  /** Defaults to `import.meta.env.MODE`; `mock` never registers (MSW owns the worker slot). */
  mode?: string;
  /** Defaults to `import.meta.env.PROD`. */
  production?: boolean;
  /** Defaults to `navigator.serviceWorker`; absent in old browsers and insecure contexts. */
  container?: Pick<ServiceWorkerContainer, 'register'> | undefined;
  location?: Pick<Location, 'protocol' | 'hostname'>;
  document?: Pick<Document, 'readyState'>;
  window?: {
    addEventListener: (
      type: 'load',
      listener: () => void,
      options?: AddEventListenerOptions,
    ) => void;
  };
  warn?: (message: string, error: unknown) => void;
}

/** Containers that already got a registration request, so a repeated call does nothing. */
const requested = new WeakSet<object>();

function isLoopback(hostname: string): boolean {
  return (
    hostname === 'localhost' ||
    hostname.endsWith('.localhost') ||
    hostname === '[::1]' ||
    hostname === '::1' ||
    /^127(?:\.\d{1,3}){3}$/.test(hostname)
  );
}

/**
 * Registers `/sw.js` (ADR-0116, OS3e): production builds only, never in `mock` mode, over https or
 * loopback. It registers at once when the page has already loaded (boot finishes after `load` on a
 * slow API), else once on `load`, so the worker's install never competes with the first paint.
 * Failures are swallowed: the app works without a worker.
 */
export function registerServiceWorker(deps: RegisterDeps = {}): void {
  try {
    const mode = deps.mode ?? import.meta.env.MODE;
    const production = deps.production ?? import.meta.env.PROD;
    if (!production || mode === 'mock') return;
    const container =
      'container' in deps
        ? deps.container
        : typeof navigator === 'undefined'
          ? undefined
          : navigator.serviceWorker;
    if (!container || requested.has(container)) return;
    const place = deps.location ?? window.location;
    if (place.protocol !== 'https:' && !isLoopback(place.hostname)) return;
    requested.add(container);
    const warn =
      deps.warn ??
      ((message, error) => {
        console.warn(message, error);
      });
    const register = () => {
      try {
        container.register('/sw.js', { scope: '/' }).catch((error: unknown) => {
          warn('service worker registration failed', error);
        });
      } catch (error) {
        warn('service worker registration failed', error);
      }
    };
    if ((deps.document ?? document).readyState === 'complete') register();
    else (deps.window ?? window).addEventListener('load', register, { once: true });
  } catch {
    // Never let the worker break boot.
  }
}
