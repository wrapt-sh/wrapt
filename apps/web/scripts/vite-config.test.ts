import { afterEach, describe, expect, it, vi } from 'vitest';
import configFor from '../vite.config.ts';

/** Resolves the config the way Vite does for a mode. */
function resolve(mode: string) {
  const result = configFor({
    mode,
    command: mode === 'production' ? 'build' : 'serve',
  });
  return result;
}

afterEach(() => {
  vi.unstubAllEnvs();
});

describe('vite.config.ts per mode (plan C6)', () => {
  it('proxies /api (with the WebSocket) and /auth to the API in development', () => {
    vi.stubEnv('WRAPT_API_URL', undefined);
    const config = resolve('development');
    expect(config.server?.proxy).toEqual({
      '/api': { target: 'http://localhost:8080', ws: true, changeOrigin: false },
      '/auth': { target: 'http://localhost:8080', changeOrigin: false },
    });
    expect(config.publicDir).toBe(false);
  });

  it('honours WRAPT_API_URL', () => {
    vi.stubEnv('WRAPT_API_URL', 'http://api.example:9000');
    const proxy = resolve('development').server?.proxy;
    expect(proxy?.['/api']).toMatchObject({ target: 'http://api.example:9000', ws: true });
    expect(proxy?.['/auth']).toMatchObject({ target: 'http://api.example:9000' });
  });

  it('keeps the proxy in production mode (preview) and ships no public directory', () => {
    const config = resolve('production');
    expect(Object.keys(config.server?.proxy ?? {})).toEqual(['/api', '/auth']);
    expect(config.publicDir).toBe(false);
  });

  it('has no proxy at all in mock mode and serves msw/ as the public directory', () => {
    const config = resolve('mock');
    expect(config.server?.proxy).toBeUndefined();
    expect(config.publicDir).toBe('msw');
  });
});
