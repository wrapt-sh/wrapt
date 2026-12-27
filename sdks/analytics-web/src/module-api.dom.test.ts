import { afterEach, describe, expect, it } from 'vitest';
import { installGlobal, type HxWindow } from './bootstrap.ts';
import { makeRig, type Rig } from './testing.ts';
import type { Hx, WebModule, WebModuleHost } from './types.ts';

const full = { mode: 'full', version: 1 } as const;
let rig: Rig | undefined;

afterEach(() => {
  rig?.dispose();
  rig = undefined;
  document.head.innerHTML = '';
  delete (window as unknown as HxWindow).hx;
  delete (window as unknown as HxWindow).hxq;
});

const mod = (name: string, api?: object): WebModule => ({
  name,
  setup() {},
  ...(api ? { api } : {}),
});

describe('WebModule.api', () => {
  it('use() exposes the api as hx[name]', () => {
    rig = makeRig({ policy: full });
    const api = { ping: () => 'pong' };
    rig.hx.use(mod('probe', api));
    expect((rig.hx as unknown as Record<string, unknown>).probe).toBe(api);
  });

  it('a module without an api adds nothing', () => {
    rig = makeRig({ policy: full });
    rig.hx.use(mod('quiet'));
    expect('quiet' in rig.hx).toBe(false);
  });

  it('exposes the api before setup runs, so setup can already use hx[name]', () => {
    rig = makeRig({ policy: full });
    const api = {};
    let seen: unknown;
    const hx = rig.hx;
    hx.use({
      name: 'early',
      api,
      setup() {
        seen = (hx as unknown as Record<string, unknown>).early;
      },
    });
    expect(seen).toBe(api);
  });

  it('refuses a name that collides with an Hx method, with a warning, and does not run setup', () => {
    rig = makeRig({ policy: full });
    let ran = false;
    const original = (rig.hx as unknown as Record<string, unknown>).track;
    rig.hx.use({
      name: 'track',
      api: { evil: true },
      setup() {
        ran = true;
      },
    });
    expect((rig.hx as unknown as Record<string, unknown>).track).toBe(original);
    expect(ran).toBe(false);
    expect(rig.console.warn.flat().join('\n')).toMatch(/"track".*collides/);
  });

  it('refuses every Hx method name', () => {
    rig = makeRig({ policy: full });
    const names = Object.keys(rig.hx);
    expect(names).toContain('init');
    for (const name of names) rig.hx.use(mod(name, {}));
    expect(rig.console.warn).toHaveLength(names.length);
  });

  it('a module queued on hxq before the tracker loads gets its api as hx[name]', () => {
    rig = makeRig({ policy: full, init: false });
    const w = window as unknown as HxWindow;
    const api = { ready: () => Promise.resolve() };
    w.hxq = [['use', mod('queued', api)]];
    const hx = installGlobal(rig.env, null);
    expect((hx as unknown as Record<string, unknown>).queued).toBe(api);
    // and one pushed after the load
    const later = {};
    w.hxq.push(['use', mod('later', later)]);
    expect((hx as unknown as Record<string, unknown>).later).toBe(later);
    hx.destroy();
  });

  it('a name collision on the hxq path warns and is ignored', () => {
    rig = makeRig({ policy: full, init: false });
    const w = window as unknown as HxWindow;
    w.hxq = [['use', mod('flush', {})]];
    const hx: Hx = installGlobal(rig.env, null);
    expect(typeof hx.flush).toBe('function');
    expect(rig.console.warn.flat().join('\n')).toMatch(/collides/);
    hx.destroy();
  });
});

describe('init({flags})', () => {
  const srcs = (): (string | null)[] =>
    [...document.querySelectorAll('script')].map((s) => s.getAttribute('src')).sort();

  it('injects {apiHost}/x.js once next to a.js and f.js when flags is true', () => {
    rig = makeRig({
      policy: full,
      env: { loadModules: true },
      init: { apiHost: '/_hx', flags: true },
    });
    expect(srcs()).toEqual(['/_hx/a.js', '/_hx/f.js', '/_hx/x.js']);
    const x = document.querySelector('script[data-hx-module="x"]') as HTMLScriptElement;
    expect(x.async).toBe(true);
  });

  it('is off by default', () => {
    rig = makeRig({ policy: full, env: { loadModules: true }, init: { apiHost: '/_hx' } });
    expect(srcs()).toEqual(['/_hx/a.js', '/_hx/f.js']);
  });

  it('works in app mode with the other modules off', () => {
    rig = makeRig({
      policy: full,
      env: { loadModules: true },
      init: { mode: 'app', flags: true, apiHost: '/proxy/_hx' },
    });
    expect(srcs()).toEqual(['/proxy/_hx/x.js']);
  });

  it('does nothing without loadModules (ESM)', () => {
    rig = makeRig({ policy: full, env: { loadModules: false }, init: { flags: true } });
    expect(document.querySelectorAll('script')).toHaveLength(0);
  });
});

describe('module host and init', () => {
  it('inited() is false before init and true after, and onChange fires once when init completes', () => {
    rig = makeRig({ policy: full, init: false });
    let host: WebModuleHost | undefined;
    rig.hx.use({
      name: 'probe',
      setup(h) {
        host = h;
      },
    });
    let changes = 0;
    host?.onChange(() => {
      changes += 1;
    });
    expect(host?.inited()).toBe(false);
    rig.hx.init({ key: 'pk_test_example' });
    expect(host?.inited()).toBe(true);
    expect(changes).toBe(1);
  });
});
