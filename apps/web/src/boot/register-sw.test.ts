import { describe, expect, it, vi } from 'vitest';
import { registerServiceWorker, type RegisterDeps } from './register-sw';

function setup(overrides: Partial<RegisterDeps> & { ready?: DocumentReadyState } = {}) {
  const register = vi.fn<(url: string, options?: RegistrationOptions) => Promise<unknown>>(() =>
    Promise.resolve({}),
  );
  let onLoad: (() => void) | undefined;
  const warn = vi.fn();
  const { ready = 'complete', ...rest } = overrides;
  const deps: RegisterDeps = {
    mode: 'production',
    production: true,
    container: { register } as unknown as ServiceWorkerContainer,
    location: { protocol: 'https:', hostname: 'wrapt.example' },
    document: { readyState: ready },
    window: {
      addEventListener: (_type, listener) => {
        onLoad = listener;
      },
    },
    warn,
    ...rest,
  };
  return { deps, register, warn, load: () => onLoad?.(), hasListener: () => onLoad !== undefined };
}

describe('registerServiceWorker (OS3e)', () => {
  it('registers /sw.js with scope / at once when the page has already loaded', () => {
    const { deps, register, hasListener } = setup();
    registerServiceWorker(deps);
    expect(register).toHaveBeenCalledExactlyOnceWith('/sw.js', { scope: '/' });
    expect(hasListener()).toBe(false);
  });

  it('waits for the load event when the page is still loading, and only registers once', () => {
    const { deps, register, load } = setup({ ready: 'interactive' });
    registerServiceWorker(deps);
    expect(register).not.toHaveBeenCalled();
    load();
    expect(register).toHaveBeenCalledExactlyOnceWith('/sw.js', { scope: '/' });
  });

  it('is idempotent: a repeated call does not register twice', () => {
    const { deps, register } = setup();
    registerServiceWorker(deps);
    registerServiceWorker(deps);
    expect(register).toHaveBeenCalledTimes(1);
  });

  it('does nothing in mock mode, outside production, or without serviceWorker', () => {
    for (const override of [
      { mode: 'mock' },
      { production: false },
      { container: undefined },
    ] satisfies Partial<RegisterDeps>[]) {
      const { deps, register, hasListener } = setup(override);
      registerServiceWorker(deps);
      expect(register).not.toHaveBeenCalled();
      expect(hasListener()).toBe(false);
    }
  });

  it('does nothing on plain http, except loopback', () => {
    const insecure = setup({ location: { protocol: 'http:', hostname: 'wrapt.example' } });
    registerServiceWorker(insecure.deps);
    expect(insecure.register).not.toHaveBeenCalled();
    for (const hostname of ['localhost', '127.0.0.1', '[::1]']) {
      const loopback = setup({ location: { protocol: 'http:', hostname } });
      registerServiceWorker(loopback.deps);
      expect(loopback.register).toHaveBeenCalledTimes(1);
    }
  });

  it('swallows a rejected registration and logs it once', async () => {
    const { deps, register, warn } = setup();
    register.mockRejectedValueOnce(new Error('denied'));
    registerServiceWorker(deps);
    await Promise.resolve();
    await Promise.resolve();
    expect(warn).toHaveBeenCalledTimes(1);
  });

  it('swallows a registration that throws at once', () => {
    const { deps, register, warn } = setup();
    register.mockImplementationOnce(() => {
      throw new Error('boom');
    });
    expect(() => {
      registerServiceWorker(deps);
    }).not.toThrow();
    expect(warn).toHaveBeenCalledTimes(1);
  });

  it('does nothing under Vitest by default (not a production build)', () => {
    expect(() => {
      registerServiceWorker();
    }).not.toThrow();
  });
});
