import { describe, expect, it } from 'vitest';
import { devFrameSource, devFrameSources } from '../vite-security-headers.ts';

describe('devFrameSource', () => {
  it('gives nothing when unset or blank', () => {
    expect(devFrameSource({})).toBeUndefined();
    expect(devFrameSource({ WRAPT_DEV_FRAME_SRC: undefined })).toBeUndefined();
    expect(devFrameSource({ WRAPT_DEV_FRAME_SRC: '' })).toBeUndefined();
    expect(devFrameSource({ WRAPT_DEV_FRAME_SRC: '   ' })).toBeUndefined();
  });

  it('builds the directive from one origin or a list', () => {
    expect(devFrameSource({ WRAPT_DEV_FRAME_SRC: 'http://127.0.0.1:9001' })).toBe(
      "frame-src 'self' http://127.0.0.1:9001",
    );
    expect(
      devFrameSource({
        WRAPT_DEV_FRAME_SRC: ' http://127.0.0.1:9001 , https://panels.acme.example ',
      }),
    ).toBe("frame-src 'self' http://127.0.0.1:9001 https://panels.acme.example");
  });

  it('removes duplicates and keeps the order', () => {
    expect(
      devFrameSource({
        WRAPT_DEV_FRAME_SRC: 'http://127.0.0.1:9002,http://127.0.0.1:9001,http://127.0.0.1:9002',
      }),
    ).toBe("frame-src 'self' http://127.0.0.1:9002 http://127.0.0.1:9001");
  });

  it.each([
    'http://127.0.0.1:9001/',
    'http://127.0.0.1:9001/panel',
    'http://127.0.0.1:9001?x=1',
    'http://user:pw@127.0.0.1:9001',
    'https://*.acme.example',
    '*',
    "http://127.0.0.1:9001'",
    'http://127.0.0.1:9001;script-src *',
    'http://127.0.0.1:9001 http://127.0.0.1:9002',
    'ftp://files.acme.example',
    'javascript:alert(1)',
    'panels.acme.example',
    'http://127.0.0.1:9001,',
    'http://127.0.0.1:9001,,http://127.0.0.1:9002',
  ])('throws on %s, naming it', (entry) => {
    expect(() => devFrameSource({ WRAPT_DEV_FRAME_SRC: entry })).toThrow(Error);
  });

  it('names the bad entry in the error', () => {
    expect(() =>
      devFrameSource({ WRAPT_DEV_FRAME_SRC: 'http://127.0.0.1:9001,https://x.example/path' }),
    ).toThrow('https://x.example/path');
  });
});

describe('devFrameSources plugin', () => {
  type Middleware = (
    req: unknown,
    res: { setHeader: (name: string, value: string) => void },
    next: () => void,
  ) => void;
  const run = (env: Record<string, string | undefined>) => {
    const plugin = devFrameSources(env);
    const middlewares: Middleware[] = [];
    const configure = plugin.configureServer as unknown as (server: {
      middlewares: { use: (fn: Middleware) => void };
    }) => void;
    configure({ middlewares: { use: (fn) => middlewares.push(fn) } });
    const headers: Record<string, string> = {};
    let nexted = false;
    for (const fn of middlewares) {
      fn(
        {},
        {
          setHeader: (name, value) => {
            headers[name] = value;
          },
        },
        () => {
          nexted = true;
        },
      );
    }
    return { plugin, headers, nexted, count: middlewares.length };
  };

  it('is dev only', () => {
    expect(devFrameSources({}).apply).toBe('serve');
  });

  it('sets no header when the variable is unset', () => {
    const result = run({});
    expect(result.headers).toEqual({});
  });

  it('sets the policy on every dev response when set, and calls next', () => {
    const result = run({ WRAPT_DEV_FRAME_SRC: 'http://127.0.0.1:9001' });
    expect(result.headers['Content-Security-Policy']).toBe(
      "frame-src 'self' http://127.0.0.1:9001",
    );
    expect(result.nexted).toBe(true);
  });

  it('throws at start for an invalid value', () => {
    expect(() => run({ WRAPT_DEV_FRAME_SRC: 'http://127.0.0.1:9001/x' })).toThrow(Error);
  });
});
